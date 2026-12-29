# S-EV

S-EV is a Vietnamese input method for Windows 10/11 x64 with **Telex** and
**VNI** typing methods. It ships as the portable `S-EV.exe` beside the optional
**TSF** DLL, and offers two input backends, **Hook** and **TSF**, a tray icon
with Vietnamese/English state, per-application exclusions, optional toggle
hotkeys, and portable configuration stored in `sev.json` beside `S-EV.exe`.

## Features

- **Telex đơn giản**: `tieengs` -> `tiếng`, `thuowngf` -> `thường`,
  `hoaf` -> `hòa`. A standalone `w` stays `w`; `aw`/`ow`/`uw` form
  `ă`/`ơ`/`ư`, and `uow` forms `ươ`. Telex accepts modifier keys in flexible
  order. `z` clears the active tone and otherwise types `z` literally; the
  **Z xoá dấu** toggle in settings (shown only for Telex) can disable tone
  clearing so `z` always types `z`.
- **VNI**: `a1` -> `á`, `a2` -> `à`, `a3` -> `ả`, `a4` -> `ã`, `a5` -> `ạ`;
  `a6`/`e6`/`o6` add the circumflex, `o7`/`u7` add the horn, `a8` adds breve,
  and `d9` strokes `d`. Marker order is flexible (`a61`/`a16` -> `ấ`,
  `tie6ng1` -> `tiếng`, `thu7o7ng2` -> `thường`). A repeated active marker
  cancels its mark and types that digit literally.
- **Old-style tone placement**: `hòa`, `thúy`, `khỏe`; closed syllables place
  the tone on the last vowel (`đoạn`, `toán`, `hoàng`, `thủy`) for either
  selected typing method.
- **Repeated tone marker cancels the tone and types the key literally**:
  Telex `sé` + `s` -> `ses`; VNI `a11` -> `a1`, `a66` -> `a6`, `o77` -> `o7`.
- **Accurate Backspace** removes one logical character, including Vietnamese
  characters produced by S-EV.
- **Inline suggestion safety**: in Hook mode, edits that delete characters in
  Chrome, Edge, Firefox, Brave, Opera, Vivaldi, Chromium, and Excel first emit
  a transient `·` (`U+00B7`) guard and one extra Backspace. This clears an
  app-owned inline suggestion selection instead of letting it eat a real
  Backspace, preventing inline suggestions from corrupting edits (for example
  Chrome turning `data` into `daât` instead of `dât`).
- **Two backends**:
  - **Hook** - portable, no installation, captures input at the system level.
  - **TSF** - Windows Text Services Framework text service DLL, integrated into
    Windows keyboard layouts through machine-wide registration.
  - Only one backend runs at a time.
- **Tray icon** shows **V** (orange) when Vietnamese input is enabled and **E**
  (blue) when disabled.
  - Single left-click toggles E/V immediately.
  - Double left-click opens the full settings window.
  - Right-click opens a compact, borderless popup panel (no taskbar button or
    Alt-Tab entry) with V/E, Hook/TSF, an immediate `Telex`/`VNI` picker,
    shortcuts to settings sections, and Cài đặt / Quản trị / Thoát. It closes
    when clicking outside or pressing Esc.
- **Dark settings window** with a top control strip (**Bật / Tắt**, **Bảng mã**
  Unicode, **Kiểu gõ** dropdown (`Telex`/`VNI`), **Cơ chế**), sidebar sections
  **Gõ tiếng Việt**, **Phím tắt**, **Ứng dụng**, **Hệ thống**, **Thông tin**, and
  **Lưu cài đặt**. The **Gõ tiếng Việt** section also shows the **Z xoá dấu**
  toggle only for Telex.
- **Per-application exclusions**: excluded `.exe` apps receive all keys
  unchanged. The compact **Ứng dụng** panel adds apps by typing an executable
  name, by pressing and dragging **Kéo chọn cửa sổ** onto a window (the hovered
  window gets a purple border; releasing the left button selects the window
  under the pointer and fills its process name into the text box for
  confirmation with **Thêm**), and lists excluded apps in a scrollable list
  with **Xóa** buttons.
- **Two optional hotkeys**: set one to toggle English/Vietnamese and one to
  switch Telex/VNI. Use a letter or digit with `Ctrl` / `Shift` / `Alt` / `Win`,
  or an `F1`-`F24` key with or without modifiers. A hotkey already used by
  another program is rejected and the previous registration is restored when
  possible.
- **Start with Windows**: optional hidden tray startup; writes a per-user
  `Run` entry with `--silent`.
- **Portable configuration**: `sev.json` lives beside `S-EV.exe`; saves
  keep the previous file as `sev.json.bak`.
- **Built-in update**: **Thông tin** checks the latest GitHub Release and
  requires a matching SHA-256 digest before staging the ZIP. A detached helper
  backs up `S-EV.exe` and `sev_tsf.dll`, verifies both replacements, rolls back
  the pair on failure, and reports the result after S-EV restarts.
- **Support bundle**: **Thông tin** creates `S-EV-support-<timestamp>.zip`
  beside `S-EV.exe` and opens its folder. It contains one text report with
  app/Windows/input method/backend/TSF status and sanitized recent
  errors/status; it does not include typed text, `sev.json`, excluded app
  names, or hotkey values. The ZIP is not uploaded.

## Files

- `S-EV.exe` - tray icon, settings window, global hotkeys, Hook backend, and
  TSF admin/update helpers.
- `sev_tsf.dll` - x64 TSF text service DLL, needed for TSF mode.
- `sev.json` - created beside `S-EV.exe` when settings are saved.

Keep `S-EV.exe`, `sev_tsf.dll`, and `sev.json` in the same folder. S-EV
reads the `sev.json` beside `S-EV.exe`; TSF also reads the `sev.json` beside
the loaded DLL.

## Portable Hook mode

1. Put `S-EV.exe` in any folder writable by the current user.
2. Run `S-EV.exe`; defaults are Vietnamese enabled, backend `hook`, Telex,
   no exclusions, and no hotkeys.
3. Choose `Telex` or `VNI` in the header or **Gõ tiếng Việt** section, then
   click **Lưu cài đặt**. Use the right-click panel's picker to change and save
   the method immediately.
4. Type in the target app using the selected method. Closing the settings
   window hides it to the tray; use **Thoát** in the right-click panel to exit.
5. Only one S-EV instance runs per Windows session.

Hook processes keys only when the foreground app's keyboard layout primary
language is English or Vietnamese. Other layouts pass keys through and reset
the current word. Ctrl/Alt/Win shortcuts are never swallowed, and mouse clicks
end the current word. Very short same-key bounce (a key-down within 30 ms of
the same key's key-up) is ignored, so noisy keyboard switches do not delete
twice on Backspace.

## TSF mode

TSF registration is machine-wide and requires Administrator rights. It is not
portable after registration: Windows stores the absolute path of `sev_tsf.dll`
in `HKLM\Software\Classes\CLSID\{8f6c5e20-4e9a-4e7b-9f1c-3d2a1b7c9e01}\InprocServer32`,
so do not move the DLL while it is registered.

1. Copy `S-EV.exe` and `sev_tsf.dll` into a permanent writable folder.
2. In **Hệ thống**, click **Đăng ký TSF (Quản trị)** and approve the UAC
   prompt. Alternatively, from an elevated prompt run
   `C:\Windows\System32\regsvr32.exe "C:\path\to\sev_tsf.dll"`.
3. In Windows **Settings > Time & language > Language & region > Keyboards**,
   add **S-EV Vietnamese** under **English (United States)** if needed, then
   select it with `Win+Space` or the taskbar.
4. Select backend **TSF**, keep **Bật gõ tiếng Việt** enabled, and click
   **Lưu cài đặt**. TSF processes reload `sev.json` when settings change.
5. To remove TSF, click **Gỡ đăng ký TSF (Quản trị)** in **Hệ thống** (or run
   `regsvr32.exe /u "C:\path\to\sev_tsf.dll"` elevated), then remove **S-EV
   Vietnamese** from Windows keyboard settings if it remains listed. Close apps
   that loaded the TSF DLL before moving or deleting `sev_tsf.dll`.

## Elevation and Administrator apps

- Hook running normally cannot inject input into elevated windows; those apps
  receive keys unchanged.
- With backend **Hook**, **Khởi động lại bằng quyền Administrator** in
  **Hệ thống** relaunches S-EV elevated through UAC. Before the prompt S-EV
  stops Hook and unregisters its hotkeys; if UAC is cancelled, the ordinary
  S-EV process restores its services.
- TSF loads inside the target process, so elevated apps use S-EV without a
  separate UAC prompt for each typing session.

## Settings

- **Gõ tiếng Việt** - master on/off switch (also toggled by tray single-click,
  the compact panel V/E control, and the optional hotkey), the `Telex`/`VNI`
  dropdown, the Telex-only **Z xoá dấu** toggle, and current backend/hotkey
  status.
- **Phím tắt** - editors for the E/V toggle hotkey and the Telex/VNI switch
  hotkey. A hotkey is a letter or digit with Ctrl/Shift/Alt/Win, or an F1-F24
  function key; conflicts are reported and the previous working registration
  is restored when possible.
- **Ứng dụng** - compact exclusion panel with manual entry, window drag picker,
  and a scrollable list with **Xóa** buttons.
- **Hệ thống** - start with Windows, TSF status and registration/unregistration,
  open Windows keyboard settings, and restart Hook mode as Administrator.
- **Thông tin** - software name/version, verified GitHub Release update, and
  local privacy-safe support bundle export.

## Configuration

```json
{
  "enabled": true,
  "backend": "hook",
  "input_method": "telex",
  "excluded_apps": ["code.exe", "devenv.exe"],
  "toggle_hotkey": null,
  "toggle_method_hotkey": null,
  "start_with_windows": false,
  "z_clears_tone": true
}
```

`input_method` is `"telex"` or `"vni"`; older files without it default to
`"telex"`. `z_clears_tone` defaults to `true` (old files without it keep the
same behavior); set it to `false` to make Telex `z` type literally instead of
clearing the tone. `toggle_hotkey` and `toggle_method_hotkey` are `null` when unset; an
empty string is also accepted and saved as `null`. If `sev.json` is missing,
defaults are used. Saves write a temporary file, keep the previous file as
`sev.json.bak`, and replace `sev.json` atomically. Corrupt configuration is left
untouched and defaults are used with a warning until fixed or deleted.

