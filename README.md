# S-EV

S-EV là bộ gõ tiếng Việt cho Windows 10/11 x64 với hai kiểu gõ **Telex** và
**VNI**. Ứng dụng gồm tệp chạy trực tiếp `S-EV.exe` (không cần cài đặt) đặt
cạnh DLL **TSF** tùy chọn `sev_tsf.dll`, hỗ trợ hai cơ chế nhập **Hook** và
**TSF**, biểu tượng khay hệ thống hiển thị trạng thái Việt/Anh, loại trừ theo
ứng dụng, phím tắt chuyển chế độ tùy chọn và cấu hình lưu trong `sev.json` cạnh
`S-EV.exe`.

## Tính năng

- **Telex đơn giản**: `tieengs` -> `tiếng`, `thuowngf` -> `thường`,
  `hoaf` -> `hòa`. Chữ `w` đứng riêng giữ nguyên `w`; `aw`/`ow`/`uw` tạo
  `ă`/`ơ`/`ư`, và `uow` tạo `ươ`. Telex chấp nhận thứ tự phím dấu linh hoạt.
  `z` xoá dấu thanh đang hoạt động và nếu không có dấu thì gõ ra `z`; công tắc
  **Z xoá dấu** trong Cài đặt (chỉ hiện với Telex) có thể tắt việc xoá dấu để
  `z` luôn gõ ra `z`.
- **VNI**: `a1` -> `á`, `a2` -> `à`, `a3` -> `ả`, `a4` -> `ã`, `a5` -> `ạ`;
  `a6`/`e6`/`o6` thêm dấu mũ, `o7`/`u7` thêm dấu móc, `a8` thêm dấu trăng và
  `d9` gạch chữ `d`. Thứ tự phím dấu linh hoạt (`a61`/`a16` -> `ấ`,
  `tie6ng1` -> `tiếng`, `thu7o7ng2` -> `thường`). Lặp lại phím dấu đang hoạt
  động sẽ huỷ dấu đó và gõ đúng chữ số vừa bấm.
- **Đặt dấu kiểu cũ**: `hòa`, `thúy`, `khỏe`; âm tiết đóng đặt dấu thanh ở
  nguyên âm cuối (`đoạn`, `toán`, `hoàng`, `thủy`) cho cả hai kiểu gõ.
- **Lặp phím dấu thanh**: huỷ dấu thanh và gõ chữ đó ra bình thường, ví dụ
  Telex `sé` + `s` -> `ses`; VNI `a11` -> `a1`, `a66` -> `a6`, `o77` -> `o7`.
- **Backspace chính xác**: xoá đúng một ký tự logic, kể cả ký tự tiếng Việt do
  S-EV tạo ra.
- **An toàn với gợi ý tự động trong ô nhập**: ở cơ chế Hook, khi sửa từ có xoá
  ký tự trong trình duyệt Chromium (Chrome, Edge, Brave, Sogou Explorer và các
  trình duyệt khác nạp `chrome.dll`/`chrome_elf.dll`/`msedge.dll`/`msedge_elf.dll`),
  Firefox, Opera, Vivaldi, Chromium và Excel, S-EV gửi tạm một ký tự đệm `·`
  (`U+00B7`) rồi thêm một lần Backspace. Ký tự đệm thay thế vùng gợi ý đang
  được chọn và bị xoá ngay, tránh việc gợi ý ăn mất Backspace thật (ví dụ
  Chrome biến `data` thành `daât` thay vì `dât`).
- **Hai cơ chế nhập**:
  - **Hook** - chạy trực tiếp, không cần cài đặt, bắt phím ở cấp hệ thống.
  - **TSF** - dịch vụ văn bản Windows Text Services Framework, tích hợp vào bố
    cục bàn phím qua đăng ký toàn máy.
  - Chỉ một cơ chế chạy tại một thời điểm.
- **Biểu tượng khay hệ thống** hiện **V** (màu cam) khi đang bật tiếng Việt và
  **E** (màu xanh) khi tắt.
  - Nhấp trái một lần để bật/tắt Việt/Anh ngay.
  - Nhấp trái hai lần để mở cửa sổ cài đặt đầy đủ.
  - Nhấp phải để mở bảng điều khiển thu gọn, không viền, không hiện trên thanh
    tác vụ hay danh sách Alt-Tab, gồm V/E, Hook/TSF, bộ chọn `Telex`/`VNI`
    nhanh, lối tắt tới các mục cài đặt và các nút Cài đặt / Quản trị / Thoát.
    Bảng tự đóng khi bấm ra ngoài hoặc nhấn Esc.
- **Cửa sổ cài đặt nền tối** với thanh điều khiển trên cùng (**Bật / Tắt**,
  **Bảng mã** Unicode, hộp chọn **Kiểu gõ** `Telex`/`VNI`, **Cơ chế**), thanh
  bên gồm **Gõ tiếng Việt**, **Phím tắt**, **Ứng dụng**, **Hệ thống**,
  **Thông tin** và nút **Lưu cài đặt**. Mục **Gõ tiếng Việt** cũng hiện công
  tắc **Z xoá dấu** chỉ khi chọn Telex.
- **Loại trừ theo ứng dụng**: ứng dụng `.exe` bị loại trừ nhận phím nguyên vẹn.
  Bảng **Ứng dụng** gọn cho phép nhập tên tệp chạy, hoặc bấm giữ và kéo
  **Kéo chọn cửa sổ** lên một cửa sổ (cửa sổ đang trỏ được viền tím; thả chuột
  trái sẽ chọn ngay cửa sổ dưới con trỏ và điền tên tiến trình vào ô nhập để
  xác nhận bằng **Thêm**), và hiển thị danh sách ứng dụng bị loại trừ trong
  vùng cuộn với nút **Xóa**.
- **Hai phím tắt tùy chọn**: một phím để chuyển Anh/Việt và một phím để chuyển
  Telex/VNI. Phím tắt là chữ cái hoặc chữ số kèm `Ctrl`/`Shift`/`Alt`/`Win`,
  hoặc phím chức năng `F1`-`F24` có hoặc không có phím bổ trợ. Phím tắt đã bị
  chương trình khác dùng sẽ bị từ chối và đăng ký cũ đang hoạt động được khôi
  phục khi có thể.
- **Khởi động cùng Windows**: tùy chọn khởi động ẩn xuống khay; ghi mục `Run`
  theo người dùng với tham số `--silent`.
- **Cấu hình lưu cạnh tệp chạy**: `sev.json` nằm cạnh `S-EV.exe`; mỗi lần lưu
  giữ lại tệp cũ thành `sev.json.bak`.
- **Cập nhật tích hợp**: mục **Thông tin** kiểm tra GitHub Release mới nhất và
  yêu cầu mã SHA-256 khớp trước khi tải gói ZIP. Một trình hỗ trợ tách riêng
  sao lưu `S-EV.exe` và `sev_tsf.dll`, xác minh cả hai tệp thay thế, hoàn tác cả
  cặp nếu lỗi và báo kết quả sau khi S-EV khởi động lại.
- **Gói hỗ trợ**: mục **Thông tin** tạo `S-EV-support-<timestamp>.zip` cạnh
  `S-EV.exe` và mở thư mục chứa nó. Gói chỉ có một báo cáo văn bản gồm trạng
  thái ứng dụng, Windows, kiểu gõ, cơ chế nhập, TSF và các lỗi/trạng thái gần
  đây đã được lọc riêng tư; không chứa văn bản đã gõ, `sev.json`, tên ứng dụng
  bị loại trừ hay giá trị phím tắt. Tệp ZIP không được tải lên mạng.

## Các tệp

- `S-EV.exe` - biểu tượng khay, cửa sổ cài đặt, phím tắt toàn cục, cơ chế Hook,
  trình hỗ trợ quản trị TSF và trình hỗ trợ cập nhật.
- `sev_tsf.dll` - DLL dịch vụ văn bản TSF x64, cần cho chế độ TSF.
- `sev.json` - được tạo cạnh `S-EV.exe` khi lưu cài đặt.

Giữ `S-EV.exe`, `sev_tsf.dll` và `sev.json` trong cùng thư mục. S-EV đọc
`sev.json` cạnh `S-EV.exe`; TSF cũng đọc `sev.json` cạnh DLL được nạp.

## Chế độ Hook không cần cài đặt

1. Đặt `S-EV.exe` vào một thư mục bất kỳ mà người dùng hiện tại có quyền ghi.
2. Chạy `S-EV.exe`; mặc định đang bật tiếng Việt, cơ chế `hook`, kiểu gõ Telex,
   không loại trừ ứng dụng và không đặt phím tắt.
3. Chọn `Telex` hoặc `VNI` ở thanh trên hoặc mục **Gõ tiếng Việt**, rồi bấm
   **Lưu cài đặt**. Dùng bộ chọn kiểu gõ trên bảng điều khiển nhấp phải để đổi
   và lưu ngay.
4. Gõ trong ứng dụng đích bằng kiểu gõ đã chọn. Đóng cửa sổ cài đặt sẽ thu nó
   xuống khay; dùng **Thoát** trên bảng điều khiển nhấp phải để thoát hẳn.
5. Chỉ một phiên bản S-EV chạy trong mỗi phiên Windows.

Hook chỉ xử lý phím khi ngôn ngữ chính của bố cục bàn phím ứng dụng đang hiển
thị là tiếng Anh hoặc tiếng Việt. Bố cục khác được cho qua và xoá từ hiện tại.
Tổ hợp Ctrl/Alt/Win không bao giờ bị nuốt, và nhấn chuột sẽ kết thúc từ hiện
tại. Các lần nhấn lặp cùng phím quá ngắn (phím nhấn xuống trong vòng 30 ms sau
khi phím đó nhả lên) bị bỏ qua để bàn phím chập chờn không xoá hai lần khi bấm
Backspace.

## Chế độ TSF

Đăng ký TSF có hiệu lực toàn máy và cần quyền Quản trị viên. Sau khi đăng ký,
thư mục không còn tùy ý di chuyển: Windows lưu đường dẫn tuyệt đối của
`sev_tsf.dll` trong
`HKLM\Software\Classes\CLSID\{8f6c5e20-4e9a-4e7b-9f1c-3d2a1b7c9e01}\InprocServer32`,
nên không di chuyển DLL khi đang đăng ký.

1. Sao chép `S-EV.exe` và `sev_tsf.dll` vào một thư mục cố định có quyền ghi.
2. Trong **Hệ thống**, bấm **Đăng ký TSF (Quản trị)** và chấp nhận hộp thoại
   điều khiển tài khoản người dùng (UAC). Hoặc chạy
   `C:\Windows\System32\regsvr32.exe "C:\path\to\sev_tsf.dll"` trong cửa sổ
   lệnh quản trị.
3. Trong **Cài đặt Windows > Thời gian & ngôn ngữ > Ngôn ngữ & vùng > Bàn
   phím**, thêm **S-EV Vietnamese** dưới **English (United States)** nếu cần,
   rồi chọn bằng `Win+Space` hoặc thanh tác vụ.
4. Chọn cơ chế **TSF**, giữ **Bật gõ tiếng Việt** và bấm **Lưu cài đặt**. Các
   tiến trình TSF sẽ đọc lại `sev.json` khi cài đặt thay đổi.
5. Để gỡ TSF, bấm **Gỡ đăng ký TSF (Quản trị)** trong **Hệ thống** (hoặc chạy
   `regsvr32.exe /u "C:\path\to\sev_tsf.dll"` bằng quyền quản trị), rồi xoá
   **S-EV Vietnamese** khỏi bàn phím Windows nếu vẫn còn. Đóng các ứng dụng đang
   dùng DLL TSF trước khi di chuyển hoặc xoá `sev_tsf.dll`.

## Quyền quản trị và ứng dụng chạy quyền cao

- Hook chạy quyền thường không thể chèn phím vào cửa sổ chạy quyền quản trị;
  các ứng dụng đó nhận phím nguyên vẹn.
- Với cơ chế **Hook**, nút **Khởi động lại bằng quyền Administrator** trong
  **Hệ thống** khởi động lại S-EV bằng UAC. Trước khi hiện hộp thoại, S-EV dừng
  Hook và gỡ phím tắt; nếu huỷ UAC, tiến trình S-EV quyền thường khôi phục dịch
  vụ của mình.
- TSF nạp bên trong tiến trình đích nên ứng dụng chạy quyền cao vẫn dùng được
  S-EV mà không cần UAC cho từng phiên gõ.

## Cài đặt

- **Gõ tiếng Việt** - công tắc bật/tắt chính (cũng đổi được bằng nhấp trái khay,
  nút V/E trên bảng điều khiển thu gọn và phím tắt tùy chọn), hộp chọn
  `Telex`/`VNI`, công tắc **Z xoá dấu** chỉ có với Telex và trạng thái cơ
  chế/phím tắt hiện tại.
- **Phím tắt** - chỉnh phím tắt chuyển Anh/Việt và phím tắt chuyển Telex/VNI.
  Phím tắt là chữ cái hoặc chữ số kèm Ctrl/Shift/Alt/Win, hoặc phím chức năng
  F1-F24; xung đột được báo và đăng ký cũ đang hoạt động được khôi phục khi có
  thể.
- **Ứng dụng** - bảng loại trừ gọn với nhập tay, bộ chọn cửa sổ bằng kéo thả và
  danh sách cuộn có nút **Xóa**.
- **Hệ thống** - khởi động cùng Windows, trạng thái và việc đăng ký/gỡ TSF, mở
  cài đặt bàn phím Windows và khởi động lại Hook bằng quyền Administrator.
- **Thông tin** - tên/phiên bản phần mềm, cập nhật GitHub Release có xác minh và
  xuất gói hỗ trợ cục bộ an toàn riêng tư.

## Cấu hình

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

`input_method` là `"telex"` hoặc `"vni"`; tệp cũ thiếu trường này mặc định là
`"telex"`. `z_clears_tone` mặc định là `true` (tệp cũ thiếu trường này giữ hành
vi cũ); đặt `false` để Telex gõ `z` thật thay vì xoá dấu thanh. `toggle_hotkey`
và `toggle_method_hotkey` là `null` khi chưa đặt; chuỗi rỗng cũng được chấp
nhận và lưu thành `null`. Nếu thiếu `sev.json`, giá trị mặc định được dùng. Khi
lưu, S-EV ghi tệp tạm, giữ tệp cũ thành `sev.json.bak` và thay `sev.json` một
cách nguyên tử. Cấu hình hỏng được giữ nguyên và dùng mặc định kèm cảnh báo cho
đến khi được sửa hoặc xoá.
