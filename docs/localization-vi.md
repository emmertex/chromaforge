# Chromaforge bằng tiếng Việt

- **Bật ngôn ngữ:** **Chỉnh sửa → Ngôn ngữ → Tiếng Việt** hoặc **Cài đặt → Chung → Ngôn ngữ** (`language: "vi"` trong `ui.json`). Locale hệ thống nhận: `vi`, `vi-VN`, `vi_VN`, `vi_VN.UTF-8`.
- **Phạm vi (đo 2026-10-13: 2 471 khóa):** `crates/ui-egui/locales/vi.json` (`2 222` nhãn) + `vi-formats.json` (`249` mẫu format/ngày). Phủ 100% bề mặt localizable/runtime hiện tại; lỗi kỹ thuật crate tầng dưới giữ nguyên tiếng Anh.
- **Clean-room:** dịch từ nguồn tiếng Anh Chromaforge (PhotoCraft/VectorCraft/PDFCraft chỉ tham khảo thuật ngữ cùng ngữ cảnh; không dùng tài nguyên Adobe Lightroom).

## Quy ước thuật ngữ

| English | Vietnamese |
|---|---|
| File / Folder | Tệp / Thư mục |
| Library / Album / Smart Album | Thư viện / Album / Album thông minh |
| Import / Export | Nhập / Xuất |
| Exposure / Contrast | Phơi sáng / Tương phản |
| Highlights / Shadows / Whites / Blacks | Vùng sáng / Vùng tối / Vùng trắng / Vùng đen |
| White Balance / Temperature / Tint | Cân bằng trắng / Nhiệt độ / Tông |
| Vibrance / Saturation | Độ rực rỡ / Độ bão hòa |
| Texture / Clarity / Dehaze / Grain / Vignette | Kết cấu / Độ rõ / Khử sương mù / Hạt / Tối góc |
| Tone Curve | Đường cong tông màu |
| Sharpening / Noise Reduction / AI Denoise | Làm nét / Giảm nhiễu / Khử nhiễu AI |
| Masking / Brush / Linear Gradient | Mặt nạ / Cọ / Chuyển sắc tuyến tính |
| Preset / Profile / History / Version | Thiết lập sẵn / Hồ sơ / Lịch sử / Phiên bản |
| Appearance (theme) | Giao diện |
| Subject (AI) | Chủ thể |
| Candidate / Select | Ảnh ứng viên / Chọn |
| Flag / Picked / Rejected / Unflagged | Gắn cờ / Đã chọn / Đã loại / Không gắn cờ |
| Shutter Speed | Tốc độ màn trập |
| Smart Previews | Xem trước thông minh |

- **Không dịch:** Chromaforge, GitHub, Discord, JPEG, PNG, TIFF, WebP, AVIF, HEIF, HEIC, RAW, DNG, RGB, HDR, ICC, EXIF, XMP, GPU, MCP, SAM, ISO, OK; tên album/preset/profile người dùng, tên tệp, command ID, metadata nhập tay.

## Ngày, số lượng, font & kiểm tra

- **Định dạng:** ngày `{weekday}, {day}/{month}/{year}` (`Chủ Nhật, 20/9/2026`); tháng `Tháng {month} năm {year}`; thứ date picker `T2…T7, CN`; đếm trung tính (`22 ảnh`).
- **Font:** Inter (Latin + dấu; không cần craft-fonts CJK). Kiểm tra glyph: `latin_and_cyrillic_languages_paint_panels_dialogs_and_letters_with_bundled_fonts`.
- **Kiểm tra:** `i18n::tests::translation_gaps_report` liệt kê chuỗi thiếu (không làm fail test).

```sh
cargo test -p lcc-ui-egui i18n::tests -- --nocapture
CHROMAFORGE_LANGUAGE=vi chromaforge-cli snapshot --demo -o vi.png --size 1600x1000
CHROMAFORGE_LANGUAGE=vi chromaforge-cli snapshot --demo -o vi-narrow.png --size 1280x800
```
