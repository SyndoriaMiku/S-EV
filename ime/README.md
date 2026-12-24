# S-EV

S-EV is a Vietnamese simple Telex input method for Windows 10/11 x64. It has two
backends, **Hook** and **TSF**; choose one in the tray settings. Configuration
is portable (`sev.json` beside `sev-tray.exe`), except that TSF registration
lives in the machine-wide registry.

Detailed platform limits and the remaining manual verification list are in
[`docs/limitations.md`](docs/limitations.md).

## Files

Release files are built to
`ime/target/x86_64-pc-windows-msvc/release/`:

- `sev-tray.exe` - tray icon, settings window, global toggle hotkey, Hook backend.
- `sev_tsf.dll` - x64 TSF text service DLL (needed for TSF mode).
- `sev.json` - created beside `sev-tray.exe` when settings are saved.

Keep `sev-tray.exe`, `sev_tsf.dll`, and `sev.json` in the same folder. TSF
reads `sev.json` beside the loaded DLL, while the tray reads and writes the one
beside `sev-tray.exe`.

To build from source, run this from a Visual Studio Developer PowerShell
(x64 MSVC toolchain):

```powershell
cd ime
cargo build --workspace --release --target x86_64-pc-windows-msvc
```

## Portable Hook mode (no installation)

1. Put `sev-tray.exe` in any folder where the current user can write files
   (for example `C:\Tools\S-EV\`). No Administrator rights or registry entries
   are needed.
2. Run `sev-tray.exe` normally. On first run the defaults are: Vietnamese
   input enabled, backend `hook`, no excluded apps, no toggle hotkey.
3. Left-click the tray icon once to toggle English/Vietnamese: the tray icon
   shows **E** (English, blue) or **V** (Vietnamese, orange). Double-click the
   tray icon to open the settings window. Right-click opens the compact summary
   panel (V/E, Hook/TSF, shortcuts to sections, Cài đặt, Quản trị, Thoát).
   Use **Lưu cài đặt** to write `sev.json`.
4. Type simple Telex (`Telex đơn giản`) in the target app. Examples:
   `tieengs` -> `tiếng`, `thuowngf` -> `thường`, `hoaf` -> `hòa`. A standalone
   `w` stays `w` (it does not turn into `ư`); `aw`/`ow`/`uw` still form
   `ă`/`ơ`/`ư`. Tone placement is the old style (`hòa`, `thúy`, `khỏe`).
   Backspace removes one logical character.
5. Closing the settings window hides it to the tray; use **Thoát** in the
   compact panel (right-click tray icon) to quit. Only one tray instance runs
   per Windows session.

Hook only processes keys when the foreground app's keyboard layout primary
language is English or Vietnamese. Other layouts pass keys through unchanged
and reset S-EV's word buffer. Disable other TSF IMEs (including EVKey) while
using Hook; the language check cannot detect a second TSF TIP registered under
English (United States). Ctrl/Alt/Win shortcuts are never swallowed, and mouse
clicks end the current word.

## TSF mode: fixed-path installation and HKLM registration

TSF requires an elevated registration and is **not portable after
registration**. Windows stores the absolute path of `sev_tsf.dll` in
`HKLM\Software\Classes\CLSID\{8f6c5e20-4e9a-4e7b-9f1c-3d2a1b7c9e01}\InprocServer32`,
so the DLL must stay at that path until it is unregistered. Registration is
machine-wide and needs Administrator rights. Like EVKey, S-EV registers its
keyboard entry under **English (United States)**, so you do not need to add
`vi-VN`.

1. Choose a permanent folder and copy both `sev-tray.exe` and `sev_tsf.dll`
   into it. The folder must remain writable by the user who runs the tray,
   because the tray saves `sev.json` there. Do not move or delete the DLL while
   it is registered.
2. Register the TSF DLL with the **Đăng ký TSF (Quản trị)** button in
   tray settings and approve the UAC prompt. The tray launches an elevated
   helper that loads `sev_tsf.dll` from its own folder and calls its
   `DllRegisterServer` entry point. (Alternatively, from an **elevated** prompt
   run `C:\Windows\System32\regsvr32.exe "C:\path\to\sev_tsf.dll"`.) Registration
   fails before writing if S-EV keys already exist in HKLM or a legacy HKCU
   S-EV CLSID key exists.
3. In Windows, open **Settings > Time & language > Language & region >
   Keyboards / language options for English (United States)** (menu names vary
   slightly by Windows version). Click **Add a keyboard** and choose **S-EV
   Vietnamese** if it is not already listed, then switch to it with `Win+Space`
   or the taskbar. The registered profile is initially disabled, so you must
   add/enable it once. When you select TSF as the backend and S-EV is not yet
   enabled, the tray shows a notice and tries to open Windows keyboard settings
   (`ms-settings:keyboard`).
4. In the tray settings choose backend **TSF**, keep **Bật gõ tiếng Việt**
   checked, and click **Lưu cài đặt**. The tray stops the Hook
   backend first; only one backend is active at a time. TSF processes reload
   `sev.json` as it changes, so switching backends or editing exclusions takes
   effect without restarting apps.
   Exiting the tray in TSF mode leaves the TIP active in apps; disable or
   switch away from S-EV in Windows keyboard settings (or unregister it) to
   stop TSF input.

### Removing TSF registration

1. Exit the tray, then close documents/apps that use S-EV.
2. Click **Unregister TSF (Administrator)** in tray settings and approve the
   UAC prompt (or from an **elevated** prompt run
   `C:\Windows\System32\regsvr32.exe /u "C:\path\to\sev_tsf.dll"`).

   Unregistration calls `DllUnregisterServer`. It removes the S-EV TSF profile
   and keyboard category, the HKLM CLSID tree (including `InprocServer32`), and
   any legacy HKCU S-EV CLSID key. It needs an elevated process. It runs all
   cleanup steps even if one fails and reports the first error; if an error is
   shown, re-run the command elevated and check that the entries are gone.
3. Remove **S-EV Vietnamese** manually from Windows keyboard settings if it
   remains listed; unregistration does not edit your user keyboard/language
   list.
4. Only after successful unregistration, delete the folder if desired.
   Unregistration does not delete `sev.json` or `sev.json.bak`.

## Elevation, UAC, and Administrator apps

- **Hook, normal launch:** the tray runs as the logged-in user. UIPI prevents a
  normal process from injecting input into elevated (Administrator) windows;
  those apps receive keys normally without S-EV conversion.
- **Hook, elevated tray:** with the saved backend set to `hook`, the settings
  window shows **Restart as Administrator**. Clicking it shows a UAC prompt and
  relaunches `sev-tray.exe` elevated. Before the prompt the tray stops Hook and
  unregisters its toggle hotkey; if you cancel UAC, the ordinary tray stays
  alive and restores its services (if restoration fails, the error is shown).
  There is no automatic elevation or auto-start: every elevated session must
  be started explicitly and accepts its own UAC prompt.
- **TSF:** the DLL is loaded inside the target process, so an elevated app
  loads S-EV without UAC for each typing session. The Task 1 spike verified TIP
  activation in ordinary and elevated Notepad; full production TSF typing in
  normal and elevated apps is still a manual test item (see below).

## Settings and `sev.json`

The settings window uses a dark EVKey-inspired layout: a top strip with
**Bật / Tắt**, **Bảng mã**, **Kiểu gõ**, and **Cơ chế**, a sidebar with
**Gõ tiếng Việt**, **Phím tắt**, **Ứng dụng**, **Hệ thống**, and **Thông tin**,
and a fixed **Lưu cài đặt** button in the bottom bar.

- **Gõ tiếng Việt** - master on/off switch (also toggled by a single-click on
  the tray icon, the compact panel's V/E control, and the optional hotkey),
  current active backend/hotkey, and a short description of the selected
  backend. The tray icon shows **V** or **E** for that state.
- **Phím tắt** - E/V toggle hotkey shown as EVKey-style checkboxes for `Ctrl`,
  `Shift`, `Alt`, `Win` plus a key box (for example `Alt` + `Z`). Leave the key
  empty to disable. The key must be a letter, digit, or `F1`-`F24`; letters and
  digits need a modifier, while function keys may be used alone. Unsupported
  keys and duplicate modifiers are rejected. A hotkey already owned by another
  program is reported and the previous registration is restored when possible.
  EVKey's separate "restore word" and "switch mechanism" hotkeys are not
  implemented; S-EV has this one hotkey.
- **Ứng dụng** - executable basenames (for example `code.exe`), matched
  case-insensitively against the foreground app's `.exe` name. Excluded apps
  receive all keys unchanged. Type a name and click **Thêm**, or press and drag
  **Kéo chọn cửa sổ** onto another app window and release to add that window's
  process name automatically (right-click cancels the picker). **Nhập từ EVKey**
  is a one-time import: it finds EVKey's `setting.tree` (registered CLSID path,
  `EVKEY_DIR`/`EVKEY_PATH`, or standard folders) and adds the apps EVKey
  disables (`special_cases` with `vn=2`, plus `blacklist`/`off_vn`, minus
  `on_vn`/`vn=1`) to S-EV's exclusion list. S-EV never writes EVKey's file.
- **Lưu cài đặt** - validates input, writes `sev.json`, and applies changes.
  The tray single-click toggle, compact panel V/E button, and global hotkey only
  toggle the saved `enabled` flag; they do not save unsaved backend, exclusion,
  or hotkey edits in the settings window.
- **Hệ thống** - **Khởi động cùng Windows** writes or removes the current-user
  `Run` entry (`S-EV` = `"C:\path\sev-tray.exe" --silent`) so Windows login
  starts S-EV hidden in the tray without opening the settings window. The same
  screen contains TSF registration (**Đăng ký TSF (Quản trị)** /
  **Gỡ đăng ký TSF (Quản trị)**), **Mở cài đặt bàn phím Windows**, and Hook's
  **Khởi động lại bằng quyền Administrator**. The TSF helper loads `sev_tsf.dll`
  from the same folder and calls its COM registration entry points; Windows
  shows a UAC prompt.
- **Thông tin** - shows the S-EV name, version, and **Cập nhật phiên bản**. The
  update button checks the latest GitHub Release, downloads its portable zip,
  and restarts the tray after replacing `sev-tray.exe` and `sev_tsf.dll` in the
  current folder.

Config example:

```json
{
  "enabled": true,
  "backend": "hook",
  "excluded_apps": ["code.exe", "devenv.exe"],
  "toggle_hotkey": null,
  "start_with_windows": false
}
```

`toggle_hotkey` is `null` when unset; an empty string (`""`) is also accepted
and saved as `null`.

`sev.json` lives beside `sev-tray.exe`. If it is missing, defaults are used. A
save writes a temporary file, keeps the previous file as `sev.json.bak`, and
replaces `sev.json` atomically. If `sev.json` is corrupt or contains invalid
exclusions, the tray keeps the file untouched, uses defaults with a warning,
and refuses to save until you fix or delete the corrupt file.

## Known limitations

- **Hook** types by synthesizing Backspace and Unicode input. It cannot see
  app-owned inline suggestions, selected autocomplete text, or raw-input
  state, so apps with selected inline suggestions, raw-input games, or
  anti-cheat checks may mishandle or ignore its edits. See
  [`docs/limitations.md`](docs/limitations.md) for details.
- **Hook** only supports English or Vietnamese keyboard layouts; other layouts
  pass through. Disable other TSF IMEs (for example EVKey) while using Hook,
  because a second TSF TIP registered under English (United States) is not
  distinguishable from the layout alone.
- **Hook and elevated apps** require the tray itself to be elevated through
  UAC. **TSF** requires Administrator registration, a fixed DLL path, and
  selecting S-EV in Windows keyboard settings.
- **Verification status:** the release x64 artifacts exist as valid x64 PE
  files and the automated workspace tests, fmt and clippy checks pass. Live
  checks passed **Hook** Telex typing in ordinary and elevated Notepad
  (`tiếng`, `thường`, `hòa`, `thúy`, `khỏe`, `đ`), single Backspace
  (`abc` → `ab`), and Ctrl+A pass-through. The engine fixes for repeated tone
  keys and closed-syllable tone placement are covered by automated tests, and
  **TSF** was verified in a real Win32 edit control (`ddoanj` → `đoạn`,
  `sess` → `ses`, `session` → `sesion`, `hoaf` → `hòa`, `tieengs` → `tiếng`,
  `thuowngf` → `thường`, `toans` → `toán`). The engine now follows **simple
  Telex** (standalone `w` stays `w`; `aw`/`ow`/`uw` still shape vowels). Tray
  E/V icon state, single-click toggle, double-click settings, right-click
  compact panel, the hotkey checkbox/key UI, auto-start Run-key registration,
  the window-drag app picker, the one-time EVKey import, and the GitHub release
  update check were exercised locally. The remaining manual matrix (Word,
  browser and search suggestions, VS Code IntelliSense, Windows Terminal,
  Notepad TSF typing, excluded apps, repeated Backspace, user-reported
  Edge/Chrome Hook Backspace double-delete, and final TSF register/unregister
  cleanup) is still **not fully verified**; see
  [`docs/limitations.md`](docs/limitations.md#remaining-manual-verification).
