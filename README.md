# Temperature Widget

Widget nổi trên màn hình Windows 11. Nó hiển thị **nhiệt độ, công suất điện và mức tải** của CPU, GPU và RAM bằng các vòng tròn, trên nền kính trong kiểu *liquid glass*.

![widget](docs/screenshot.png)

- Viết bằng **Rust** thuần (Win32 + Direct2D). Chỉ một file exe khoảng 480 KB, dùng khoảng **25 MB RAM**.
- Tự đọc cảm biến, không cần LibreHardwareMonitor hay HWiNFO chạy nền.
- **Tự chọn thông số**: nhiệt, điện, tải CPU; nhiệt, điện, tải GPU; RAM. Các vòng luôn xếp theo nhóm CPU rồi GPU. Bật cùng lúc bao nhiêu cũng được, cửa sổ tự giãn hoặc co cho vừa.
- **FPS game đang chơi**: đo theo cách PresentMon (sự kiện Present của DirectX qua ETW). Bật vòng FPS thì widget tự ghim trên game; cần chạy game ở chế độ cửa sổ hoặc toàn màn hình không viền.
- **Số êm, FPS tức thời**: FPS cập nhật 4 lần mỗi giây; các chỉ số khác là trung bình 3 giây gần nhất nên không nhảy loạn.
- **Biểu đồ 5 phút**: rê chuột lên một vòng để xem lịch sử, kèm mức thấp và cao nhất.
- **Cảnh báo quá nhiệt**: khi vượt ngưỡng (70–95°C) thì viền nhấp nháy đỏ và Windows hiện thông báo.
- **Chữ tự đổi màu**: chuyển sang chữ tối khi phía sau widget là nền sáng.
- **Độ đậm nền**: cuộn chuột trên widget hoặc kéo thanh trượt, từ trong hẳn tới che kín.
- **Chuột bấm xuyên qua** widget, và **tự ẩn khi chơi game hoặc xem toàn màn hình**.
- Kéo thả như sticky note, tự hít vào mép màn hình, nhớ vị trí.
- Menu chuột phải (trên widget hoặc icon khay): ghim trên cùng, chọn GPU, kiểu kính (Trong suốt / Kính mờ / Acrylic), kích thước 75–150%, khởi động cùng Windows.

## Tải về

Bản mới nhất: vào mục **Releases**, tải `TemperatureWidget-v0.4.5-win-x64.zip`, giải nén rồi chạy `TemperatureWidget.exe`.

Muốn dùng bộ cài đặt: tải `TemperatureTools-Setup-1.1.1.exe` ở bản [v0.4.4](https://github.com/davik30062005/TemperatureWidget/releases/tag/v0.4.4) (kèm widget 0.4.4). Bộ cài cho chọn cài widget, app [Chỉnh quạt](https://github.com/davik30062005/cpu-fan-control-3d) hoặc cả hai, và khởi động cùng Windows.

## Yêu cầu

| | |
|---|---|
| Hệ điều hành | Windows 11 (22H2 trở lên để có nền kính) |
| CPU | AMD Ryzen (Zen 1–5) hoặc Intel Core |
| GPU | AMD Radeon (ADL), NVIDIA (NVML), Intel Arc và GPU tích hợp Intel (API của Windows) |
| Driver | [PawnIO](https://pawnio.eu) phải được cài để đọc cảm biến CPU |
| Quyền | Administrator (app tự hỏi UAC khi mở) |

Tải CPU, tải GPU và RAM hiện được mà không cần PawnIO. Nếu không đọc trực tiếp được CPU, app tự dùng cảm biến của Windows: nhiệt từ vùng nhiệt ACPI (laptop thường có) và điện từ bộ đếm Energy Meter. Dòng xám trên cùng của menu chuột phải cho biết CPU đang được đọc qua đâu. Hỗ trợ CPU Intel, GPU NVIDIA và GPU Intel đã viết theo tài liệu nhưng **chưa được thử trên máy thật**.

**GPU tích hợp Intel** không có cảm biến nhiệt riêng (nằm chung đế với CPU), nên vòng nhiệt GPU hiện nhiệt của đế chip, tức nhiệt package CPU. Điện năng lấy từ bộ đếm RAPL phần đồ họa (PP1).

## Cách đọc cảm biến

- **Nhiệt CPU AMD**: thanh ghi `Tctl` (SMN `0x59800`), giống mục "CPU (Tctl/Tdie)" trong HWiNFO.
- **Nhiệt CPU Intel**: `TjMax − IA32_PACKAGE_THERM_STATUS`.
- **Công suất CPU**: bộ đếm năng lượng RAPL của cả gói CPU, giống mục "CPU Package Power".
- **GPU AMD**: thư viện ADL (`atiadlxx.dll` lấy từ thư mục của driver đang chạy trong DriverStore, không có thì lấy bản trong System32). Dòng Polaris dùng Overdrive N/6, dòng mới dùng PMLog. Tải lấy từ bộ đếm `GPU Engine` của Windows cho khớp Task Manager (số của ADL là mức tức thời nên nhảy loạn), không có thì mới dùng ADL. ADL không đọc được nhiệt thì lấy của Windows.
- **GPU NVIDIA**: thư viện NVML của driver.
- **GPU Intel** (và card không có ADL/NVML): nhiệt độ qua `D3DKMTQueryAdapterInfo` (nguồn Task Manager dùng), tải qua bộ đếm hiệu năng `GPU Engine`.
- **Tải CPU / RAM**: `GetSystemTimes`, `GlobalMemoryStatusEx`.

Phần cứng được truy cập qua driver PawnIO với hai module `AMDFamily17.bin` và `IntelMSR.bin`, lấy từ [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) (LGPL-2.1). Hằng số và công thức tham khảo từ [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor).

## Build

Cần Rust (toolchain `stable-x86_64-pc-windows-gnu` hoặc MSVC):

```powershell
cargo build --release
```

File chạy nằm ở `target\release\TemperatureWidget.exe`. Icon được `build.rs` tự nhúng vào exe, không cần rc.exe hay windres. Muốn vẽ lại icon thì chạy `assets\mkicon.ps1`.

Chạy thử giao diện mà không cần quyền Admin: `TemperatureWidget.exe --test` (dùng file cài đặt riêng).

## Giấy phép

Mã nguồn dùng giấy phép MIT (xem `LICENSE`). Hai file `assets/*.bin` thuộc PawnIO.Modules, giấy phép LGPL-2.1.
