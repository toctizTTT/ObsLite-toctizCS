# Known issues / Lỗi đã biết (custom edition)

Danh sách bug phát hiện khi kiểm tra bản custom `v0.9.13-custom`, kèm trạng thái.
*Bugs found while auditing the custom build `v0.9.13-custom`, with their status.*

| # | Mức độ / Severity | Lỗi / Issue | Trạng thái / Status |
|---|---|---|---|
| 1 | **Crash** | Bấm hotkey **Save Replay** → app crash (`USER32.dll`, `0xc0000005`, fault offset `0x1f18b`, nằm trong `DrawTextW`). Nguyên nhân: pop-up toast Win32 GDI vẽ chữ bằng `DrawTextW(... DT_END_ELLIPSIS)` trên luồng riêng (stack chỉ 128 KB). *Hotkey Save Replay crashed the app inside `DrawTextW` of the GDI toast.* | **Đã sửa / Fixed**: bỏ `DrawTextW` ở cả `replay_toast` lẫn `flash`, vẽ bằng `GetTextExtentExPointW` + `TextOutW` (tự cắt chữ bằng `…`), tăng stack luồng toast lên 1 MB (`src/win/sys.rs`). **Cần bạn test lại trên máy thật.** |
| 2 | Cao / High | **Close to tray** dùng `Visible(false)` → cửa sổ ẩn hẳn khiến eframe ngừng xử lý hotkey/tray (Save Replay có thể "chết" khi đang ẩn). *Hidden window stops eframe from handling hotkeys / tray clicks.* | **Đã sửa / Fixed**: đưa xuống tray bằng `Minimized(true)` + bỏ nút taskbar (giống cơ chế minimize-to-tray gốc) (`src/app.rs`). |
| 3 | Cao / High | Preset **Low Latency** (mặc định) vô tình đặt `CODECAPI_AVEncCommonQualityVsSpeed = 0` (nhanh nhất / chất lượng thấp nhất) → đổi hành vi mã hóa mặc định so với upstream. *Default preset silently lowered encoder quality.* | **Đã sửa / Fixed**: Low Latency giữ nguyên như upstream, chỉ `Balanced`/`Quality` mới đặt `QualityVsSpeed` (`src/win/mf.rs`). |
| 4 | Trung bình / Medium | **Start with Windows** ghi đường dẫn exe lúc bật công tắc; di chuyển/đổi tên file exe (vd. `obs-lite (1).exe` trong `Downloads`) thì mất khởi động cùng Windows. *Run entry goes stale when the exe is moved/renamed.* | **Đã sửa / Fixed**: mỗi lần mở app, nếu công tắc bật thì ghi lại đường dẫn hiện tại. |
| 5 | Trung bình / Medium | Khởi động `--minimized` tạo cửa sổ `visible(false)` (cùng nguyên nhân #2). *`--minimized` start used a hidden window (same cause as #2).* | **Đã sửa / Fixed**: tạo ẩn, rồi hiện + thu nhỏ ngay (không nút taskbar). **Chưa kiểm chứng trên máy thật** — nếu thấy cửa sổ nháy, báo lại. |
| 6 | Thấp / Low | Audio bitrate `256` / `320 kbps`: bộ mã hóa AAC có sẵn của Windows thường chỉ nhận tối đa 192 kbps nên tự hạ về 192. *Windows' built-in AAC caps at ~192 kbps; higher values fall back.* | **Giới hạn của Windows / Platform limit** (bật `encoder.log` để xem). |
| 7 | Thấp / Low | `Rate Control = CQP` và chọn encoder `Intel/NVIDIA/AMD` phụ thuộc driver; driver có thể từ chối và giữ mặc định. *Driver-dependent; may be ignored by some drivers.* | **Giới hạn driver / Driver limit** (xem `encoder.log`). |
| 8 | Thấp / Low | Auto-start Replay thử tối đa 3 lần (cách 2 giây); nếu nguồn quay chưa được chọn/sẵn sàng sau ~8 giây thì dừng, phải bật tay. *Auto-start gives up after 3 retries.* | **Theo thiết kế / By design** |
| 9 | Thấp / Low | Máy dev thiếu MSVC `link.exe`/`rc.exe` nên chỉ chạy được `cargo check` (toolchain GNU), chưa chạy được test/UI cục bộ; build thật chạy trên GitHub Actions. *Only `cargo check` was possible locally; real builds run on GitHub Actions.* | **Ghi chú / Note** |

## Cách báo lỗi / How to report
Bật **Settings → Advanced → Log encoder diagnostics** để có `encoder.log` (cạnh `settings.json`), và đính kèm sự kiện *Application Error* trong Windows Event Viewer nếu app crash.
