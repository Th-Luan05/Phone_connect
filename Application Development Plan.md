# Kế hoạch Dự án: Ứng dụng Kết nối Android 12+ & Desktop (Fedora KDE / Windows 11)

> **Trạng thái:** Bản kế hoạch hợp nhất hoàn chỉnh (9 tính năng + Tối ưu hiệu năng On-Demand + Đóng gói phát hành). Có thể dùng trực tiếp để triển khai trọn vẹn từ đầu trong 1 lần chạy.  
> **Cập nhật lần cuối:** 2026-12-26

---

## 1. Tổng quan & Mục tiêu
Xây dựng ứng dụng kết nối ngang hàng trong mạng nội bộ (LAN/Wi-Fi) giữa điện thoại **Android 12+** và máy tính chạy **Fedora KDE (Wayland)** và **Windows 11**.

### Yêu cầu cốt lõi
* **Đa nền tảng (Cross-platform):** Chạy mượt mà trên Android 12+, Fedora KDE (Wayland) và Windows 11.
* **Hiệu năng & Tiết kiệm pin (On-Demand):** Tối ưu độ trễ thấp cho chuột 60–120Hz & trình chiếu, đồng thời **0% CPU lúc chạy ngầm** bằng cơ chế `FeatureSubscription` (chỉ chạy watcher khi mở đúng giao diện, chỉ giữ kết nối TLS + Đồng bộ thông báo 2 chiều ở chế độ nền).
* **Bảo mật:** Mã hóa toàn bộ kết nối bằng **TLS 1.3** (mTLS + certificate pinning SHA-256 sau khi ghép đôi), bảo vệ nghiêm ngặt tính năng chạy lệnh hệ thống.
* **Mở rộng dễ dàng:** Kiến trúc dạng Module/Plugin và Protocol dùng chung (Protobuf v3) giữa Rust và Kotlin.

---

## 2. Tech Stack & Cấu trúc Monorepo

### 2.1. Công nghệ sử dụng
| Thành phần | Công nghệ | Lý do lựa chọn |
| :--- | :--- | :--- |
| **Desktop Core** | **Rust** (`tokio`, `rustls`, `prost`, `mdns-sd`, `sysinfo`) | Hiệu năng cao, bộ nhớ thấp, biên dịch native cho cả Linux & Windows, an toàn bộ nhớ. |
| **Desktop UI & Tray** | **Tauri v2** (Web UI nhẹ + System Tray) | Gọn nhẹ, hỗ trợ sẵn System Tray, Auto-start và đóng gói `.rpm` / `.msi` / `.exe`. |
| **Android App** | **Kotlin + Jetpack Compose** (`minSdk 31` / Android 12+) | Native tối ưu cho Foreground Service, NotificationListener, Share Sheet, Quick Settings Tile, Touchpad đa điểm. |
| **Protocol Serialization** | **Protocol Buffers (Proto3)** (`prost` / `protobuf-kotlin-lite`) | 1 file schema dùng chung (`proto/phone_connect.proto`), gói tin cực nhỏ cho chuột 120Hz & album art, tránh lệch schema. |

### 2.2. Cấu trúc thư mục Monorepo
```text
Phone_connect/
├── Application Development Plan.md
├── proto/
│   └── phone_connect.proto        # Schema Protobuf dùng chung (Control & Data Channel)
├── desktop/
│   ├── Cargo.toml                 # Rust Workspace
│   ├── crates/
│   │   ├── phone-connect-core/    # Protobuf codegen, Network/TLS, Discovery, Pairing, File Transfer, OS Traits
│   │   └── phone-connect-os/      # Triển khai cho Linux (Wayland/D-Bus/Klipper/MPRIS) & Windows (Win32/SMTC)
│   ├── app/                       # Ứng dụng Desktop Tauri v2 (UI + System Tray)
│   └── packaging/                 # Script tường lửa (firewalld/Windows Firewall) & Autostart
└── android/                       # Ứng dụng Kotlin + Jetpack Compose (Android 12+)
```

---

## 3. Mô hình Kết nối, Bảo mật & Tối ưu Chạy ngầm

### 3.1. Mô hình kết nối (Topology) & Discovery
* **Lưu nhiều thiết bị đã ghép đôi:** 1 điện thoại có thể ghép đôi sẵn với nhiều máy tính (Fedora KDE, Windows 11) và chuyển đổi PC đang hoạt động.
* **Tự động chuyển đổi giữa nhiều PC đã ghép đôi (3 giai đoạn, tiết kiệm pin):**
  1. **0–3s đầu (Thử lại PC hiện tại):** Khi mất kết nối, thử nối lại đúng PC đang dùng (tránh nhảy nhầm khi rớt Wi-Fi thoáng qua).
  2. **3–30s (Tự chuyển PC & Cập nhật IP DHCP):** Quét LAN nhẹ (mDNS/UDP Broadcast), ưu tiên PC đã ghép đôi đang online với **IP/port mới nhất** rồi thử lần lượt các PC còn lại trong danh sách đã ghép đôi. Khi kết nối được 1 PC (vd: Windows), **giữ nguyên kết nối đó** và tự lưu IP mới nếu đổi DHCP — chỉ chuyển máy khi PC đó tắt/mất kết nối hoặc người dùng tự chọn lại.
  3. **Sau 30s (Tiết kiệm pin):** Nếu vẫn không có máy nào online, tắt quét nền và giảm tần suất thử dần (`15s → 30s → 60s`). Lập tức thử lại ngay khi đổi Wi-Fi hoặc mở lại app.
* **Tìm kiếm thiết bị (Discovery):** Quảng bá và quét trong LAN qua **mDNS / DNS-SD** (`_phoneconnect._tcp.local.`) kèm fallback **UDP Broadcast** (port `45678`).
* **Tối ưu quét LAN trên Android:** `LanDiscovery` chủ động chỉ chạy khi người dùng mở tab **Cài đặt** (hoặc trong pha 3–30s khi đang mất kết nối PC), tự tắt hoàn toàn khi đã kết nối hoặc chạy ngầm ổn định.

### 3.2. Ghép đôi (Pairing) & Mã hóa TLS 1.3 (mTLS)
* **Cơ chế ghép đôi:**
  1. **QR Code (chính):** Desktop hiển thị mã QR chứa `{ version, device_id, device_name, ips, port, cert_fingerprint_sha256, pairing_token, expires_at_ms }` (token dùng 1 lần, hiệu lực 120s, so sánh constant-time).
  2. **Mã PIN 6 số (dự phòng):** Sinh mã SAS 6 số gắn mật mã với phiên TLS 1.3 (`export_keying_material` theo RFC 5705) để xác nhận trên 2 màn hình.
* **Mã hóa & Lưu ý tương thích Android 12+:**
  * Toàn bộ Control Channel và Data Channel chạy trên **TLS 1.3** (mTLS + certificate pinning SHA-256).
  * **Desktop** dùng chứng chỉ tự ký **ECDSA P-256 (`secp256r1`)** (tránh Ed25519 vì Android 12 BoringSSL/Conscrypt không quảng bá `ed25519` trong `signature_algorithms`).
  * **Android** sinh chứng chỉ client ECDSA P-256 trong `AndroidKeyStore` **bắt buộc bật `KeyProperties.DIGEST_NONE`** (phục vụ `NONEwithECDSA` của Conscrypt) và dùng `X509ExtendedKeyManager` tùy chỉnh.

### 3.3. Phân tách kênh truyền & Tối ưu hiệu năng (On-Demand Subscription)
* **Control Channel (TCP + TLS 1.3, `TCP_NODELAY`, `SO_KEEPALIVE`):** Port mặc định `45679`. Framing `[4-byte big-endian length][Protobuf Envelope]`.
* **Data Channel (TCP + TLS 1.3 riêng biệt):** Port `45680`. Dành riêng cho luồng byte truyền tệp (chunk 64KB) để không gây nghẽn kênh điều khiển.
* **Chế độ chạy ngầm siêu nhẹ (không mất kết nối khi đóng cửa sổ PC hay thoát app Android):**
  * **Luôn bật khi chạy ngầm:** Kết nối TLS 1.3 (`keepAlive` + `Ping`/`Pong` nhẹ 30s), **Đồng bộ thông báo 2 chiều**, và các lệnh bấm nút chủ động (*Tìm điện thoại*, *Gửi Clipboard*, *Gửi file*). Đóng cửa sổ PC chỉ ẩn xuống **System Tray**; Android duy trì **Foreground Service (`START_STICKY`)**.
  * **Chỉ chạy khi mở đúng giao diện (`FeatureSubscription`):**
    * `media_live`: PC chỉ quét MPRIS/PipeWire (800ms) khi Android mở tab **Media** (ngủ hoàn toàn 0% CPU ở tab khác / chạy nền).
    * `pc_telemetry_live`: PC chỉ quét `sysinfo` (2s) khi Android mở **Trang chủ** và **bung rộng thẻ PC**.
    * `input_active`: Phiên `xdg-desktop-portal` (`RemoteDesktop`) trên Fedora KDE tự đóng ngay (`session.close()`) khi Android rời tab **Chuột / Trình chiếu** (hoặc không thao tác 60s / mất kết nối), giúp biểu tượng *Remote Control* trên panel biến mất ngay.
    * `phone_telemetry_live`: Android chỉ gửi Pin/Wi-Fi/RAM định kỳ 15s khi cửa sổ PC đang hiển thị; khi PC ẩn xuống Tray thì dừng gửi định kỳ và chỉ đẩy 1 gói thụ động qua `ACTION_BATTERY_CHANGED` nếu pin chạm mốc **≤20%** hoặc **100%**.

---

## 4. Đặc tả chi tiết 9 Tính năng

### 4.1. Chia sẻ Clipboard hai chiều
* Văn bản thuần (Plain Text / URL), giới hạn tối đa **1 MB**; tự nhận diện URL để mở nhanh trên trình duyệt; chống Echo Loop bằng `sha256` + `origin_device_id`.
* **Gửi thủ công theo nút bấm (không tự động đẩy 2 chiều):**
  * **Desktop → Android:** Nút *"Gửi Clipboard sang ĐT"* trên giao diện Tauri và trong menu **System Tray**.
  * **Android → Desktop:** Nút *"Gửi Clipboard"* trong app, trên **Persistent Notification** (cùng nút *"Gửi file"*), hoặc trên **Quick Settings Tile** (qua `ClipboardActionActivity` để vượt giới hạn đọc clipboard nền của Android 12+).

### 4.2. Truyền tệp tin (File Transfer)
* Gửi **nhiều tệp cùng lúc (batch)** và **cả thư mục** (giữ nguyên cấu trúc `relative_path`), chặn Path Traversal (`..`), tự động chấp nhận từ thiết bị đã ghép đôi và lưu vào thư mục cấu hình (tự đổi tên an toàn khi trùng).
* Chạy trên **Data Channel** riêng, lưu tạm `.phoneconnect_part/*.part` để **Resume theo đúng `resume_offset`** khi rớt mạng, kiểm tra toàn vẹn **SHA-256**, hiển thị tiến trình và nút Hủy.
* Tích hợp **Android Share Sheet** (`ACTION_SEND` / `ACTION_SEND_MULTIPLE`) và nút **"Gửi file"** trên Persistent Notification.

### 4.3. Chạy lệnh hệ thống (Remote Command)
* **Mặc định (An toàn – Preset Commands):** Quản lý danh sách lệnh định sẵn (Whitelist) ngay trong cài đặt Desktop (Khóa máy, Ngủ, lệnh tùy chỉnh…); Android chỉ gửi `command_id` (có hộp thoại xác nhận nếu bật `require_confirm`).
* **Nâng cao (Opt-in – One-shot Command):** Công tắc bật/tắt (mặc định **TẮT**) trên Desktop cho phép chạy lệnh đơn lẻ qua `bash -c` / `powershell -NoProfile -Command` có timeout và trả về `stdout`, `stderr`, `exit_code`.

### 4.4. Điều khiển chuột (Remote Mouse – Touchpad)
* Touchpad đa điểm thuần (không kèm bàn phím ảo): di chuyển tương đối `(dx, dy)` 60–120Hz, 1 ngón = Click trái, 2 ngón = Click phải / Cuộn dọc-ngang, 3 ngón = Click giữa, nút Giữ-kéo (Drag & Drop), thanh chỉnh độ nhạy.
* **Fedora KDE (Wayland):** `xdg-desktop-portal` (`RemoteDesktop` qua `ashpd`), khởi tạo lazy, lưu `wayland_restore_token` và tự đóng phiên khi không dùng (`input_active = false` hoặc idle 60s). **Windows 11:** Win32 `SendInput`.

### 4.5. Điều khiển đa phương tiện (Media Control)
* Play, Pause, Play/Pause, Next, Previous, Stop, **Seekbar tua thời gian**, hiển thị Tên bài/Nghệ sĩ/Album/**Ảnh bìa (Album Art ≤ 256×256 JPEG, cache theo hash)**, chọn đa trình phát và thanh kéo **Âm lượng hệ thống / Mute**.
* Đồng bộ thời gian thực 2 chiều khi thao tác trên PC (kích hoạt khi Android đang ở tab **Media**).
* **Fedora KDE:** MPRIS (`zbus`) + PipeWire (`wpctl`). **Windows 11:** Windows SMTC + Core Audio (`IAudioEndpointVolume`).

### 4.6. Chuyển trình chiếu (Presentation Remote)
* Các nút điều khiển: Slide tiếp (`Right`), Slide trước (`Left`), Bắt đầu (`F5`), Từ slide hiện tại (`Shift+F5`), Màn hình đen (`B`), Thoát (`Esc`).
* Hỗ trợ **nút cứng Tăng/Giảm âm lượng** trên Android để chuyển slide kèm rung phản hồi nhẹ (có công tắc bật/tắt).

### 4.7. Đồng bộ thông báo 2 chiều, Chống trùng lặp & Trả lời nhanh (Messenger / Zalo / SMS)
* **Hai chiều đầy đủ (Điện thoại ↔ PC)** + đồng bộ xóa thông báo 2 chiều.
* **Trả lời nhanh từ PC (Inline Reply):**
  * Android dùng `NotificationListenerService` trích xuất `RemoteInput` + `PendingIntent` (kể cả `WearableExtender`) lưu theo `reply_id`, thực thi trả lời Messenger/Zalo/Telegram/SMS ngay mà không cần mở khóa màn hình.
  * Desktop hiển thị cả trên **thông báo gốc hệ điều hành** (KDE Plasma `org.freedesktop.Notifications` hỗ trợ `inline-reply` & `NotificationReplied`/`NotificationClosed`; Windows 11 Toast) **VÀ** trong tab **"Thông báo"** của app Tauri.
* **Chống trùng lặp & Bộ lọc:** Bỏ qua `com.phoneconnect` / `Phone Connect` (chống echo loop), bỏ `FLAG_GROUP_SUMMARY` / `FLAG_ONGOING_EVENT` / `FLAG_FOREGROUND_SERVICE`, khử lặp theo `(notification_key, content_sha256)` trong cửa sổ 60s, hỗ trợ **Bộ lọc ứng dụng** trên cả Android và Desktop.

### 4.8. Giám sát thông số 2 chiều (Device Telemetry Monitoring)
* **Điện thoại → PC:** Pin %, trạng thái sạc, Wi-Fi SSID/dBm, **RAM đã dùng / tổng (và RAM trống)**; tự phát thông báo cảnh báo trên PC khi điện thoại **pin yếu (≤20%)** hoặc **sạc đầy (100%)** (chống báo lặp bằng hysteresis).
* **PC → Điện thoại:** % CPU, RAM (đã dùng / tổng), nhiệt độ CPU/GPU, Pin laptop & trạng thái sạc, tốc độ mạng Up/Down (hiển thị khi bung rộng thẻ PC trên Trang chủ Android).

### 4.9. Tìm điện thoại (Find My Phone)
* Kích hoạt từ nút **"Tìm điện thoại"** (kèm tuỳ chọn *"Nháy đèn Flash"*) trên app Desktop Tauri hoặc **System Tray**.
* Android phát chuông lớn tổng hợp trực tiếp bằng **`AudioTrack` (`AudioAttributes.USAGE_ALARM`)** vượt chế độ Im lặng/Rung (tự lưu & khôi phục âm lượng báo thức cũ khi dừng, không phụ thuộc file nhạc chuông hệ thống), rung liên tục, nháy đèn Flash tuỳ chọn và bật sáng màn hình toàn phần đè màn hình khóa (`FindPhoneActivity`) với nút **"Đã tìm thấy điện thoại"** (dừng được từ cả ĐT lẫn PC).

---

## 5. Lớp trừu tượng hệ điều hành (OS Abstraction Layer)

| Thành phần | Windows 11 | Fedora KDE (Wayland) |
| :--- | :--- | :--- |
| `InputBackend` (Chuột & Slide) | Win32 `SendInput` (`windows-rs`) | `xdg-desktop-portal` `RemoteDesktop` (`ashpd`) + `restore_token` + `session.close()` |
| `ClipboardBackend` | Win32 Clipboard API (`CF_UNICODETEXT`) | D-Bus Klipper (`org.kde.klipper`) + fallback `wl-paste`/`wl-copy` |
| `MediaBackend` | Windows SMTC + Core Audio (`IAudioEndpointVolume`) | MPRIS qua D-Bus (`zbus`) + PipeWire (`wpctl`) + nén ảnh bìa `image` |
| `CommandBackend` | `tokio::process::Command` (`powershell.exe`) | `tokio::process::Command` (`/bin/bash`) |
| `NotificationBridge` | WinRT Toast Notification | D-Bus `org.freedesktop.Notifications` (`inline-reply`, `NotificationReplied`, `NotificationClosed`, `BecomeMonitor`) |
| `Telemetry` | `sysinfo` + `GetSystemPowerStatus` | `sysinfo` + `/sys/class/power_supply/BAT*` |

---

## 6. Protocol Schema (Protobuf v3)

File nguồn chuẩn: [`proto/phone_connect.proto`](file:///home/luan/Documents/Phone_connect/proto/phone_connect.proto).

* **Control Channel (`Envelope`):** `id`, `timestamp_ms`, `oneof payload`:
  * Kết nối & Tối ưu: `Hello`, `PairRequest`, `PairResponse`, `Ping`, `Pong`, `ErrorMessage`, `FeatureSubscription` (`media_live`, `pc_telemetry_live`, `phone_telemetry_live`, `input_active`).
  * 9 tính năng: `ClipboardSync`, `FileOffer`/`FileOfferAck`/`FileProgress`/`FileCancel`/`FileComplete`, `CommandListRequest`/`CommandListResponse`/`CommandExecRequest`/`CommandExecResponse`, `MouseEvent`, `MediaStateUpdate`/`MediaCommand`/`VolumeUpdate`/`VolumeSet`, `PresentationAction`, `FindPhoneRequest`/`FindPhoneStatus`, `PhoneTelemetryUpdate`/`PcTelemetryUpdate`, `NotificationEvent`/`NotificationDismiss`/`NotificationReplyRequest`/`NotificationReplyResponse`.
* **Data Channel:** Length-prefixed `DataStreamHeader` (`transfer_id`, `file_id`, `offset`, `length`) theo sau bởi `length` raw bytes, kết thúc bằng `FileComplete` xác nhận `sha256`.

---

## 7. Lộ trình triển khai hợp nhất (WBS – 5 Giai đoạn)

### Giai đoạn 1: Monorepo, Protocol Schema & Khung Desktop Tauri *(Hoàn thành)*
- [x] **1.1** Tạo file `proto/phone_connect.proto` hoàn chỉnh cho cả 9 tính năng + Pairing + File Resume + `FeatureSubscription`.
- [x] **1.2** Khởi tạo Rust Workspace (`desktop/Cargo.toml`) với `phone-connect-core` biên dịch tự động Protobuf qua `prost-build` và các trait OS Abstraction (`InputBackend`, `ClipboardBackend`, `MediaBackend`, `CommandBackend`).
- [x] **1.3** Khởi tạo ứng dụng Desktop **Tauri v2** (`desktop/app/`) có System Tray (ẩn xuống tray khi đóng cửa sổ), giao diện 4 tab (**Tổng quan & Ghép đôi**, **Thông báo**, **Thiết bị tin cậy**, **Cài đặt**).

### Giai đoạn 2: Lõi mạng, Discovery, Pairing & Bảo mật TLS 1.3 *(Hoàn thành)*
- [x] **2.1** Sinh & lưu trữ chứng chỉ TLS tự ký **ECDSA P-256** (`cert.pem`/`key.pem`) + SHA-256 fingerprint và `ConfigStore` (`config.json`).
- [x] **2.2** Triển khai **mDNS** (`mdns-sd`) + fallback **UDP Broadcast** (`45678`).
- [x] **2.3** Triển khai `ControlServer` (TCP `TCP_NODELAY` + TLS 1.3 + kênh `outbound_sender()` đẩy chủ động) và `DataServer` (TCP + TLS 1.3 riêng cho truyền tệp).
- [x] **2.4** Triển khai `PairingManager` (QR Code token dùng 1 lần 120s + PIN 6 số SAS gắn `export_keying_material`) và kiểm thử end-to-end.

### Giai đoạn 3: Toàn bộ Backend Desktop & Tối ưu On-Demand *(Hoàn thành)*
- [x] **3.1** **Chuột & Trình chiếu:** `xdg-desktop-portal` (`RemoteDesktop` + `restore_token` + tự đóng phiên theo `input_active` / idle 60s) trên Fedora KDE và `SendInput` trên Windows 11.
- [x] **3.2** **Media & Âm lượng:** MPRIS (`zbus`) + PipeWire (`wpctl`) + nén ảnh bìa ≤ 256×256 trên Fedora KDE; SMTC + Core Audio trên Windows 11; `spawn_media_watcher` chỉ chạy khi `media_live = true`.
- [x] **3.3** **Clipboard thủ công:** Klipper D-Bus / `wl-clipboard` (Fedora) & Win32 (Windows) + chống Echo Loop SHA-256 + nút gửi trên giao diện & System Tray.
- [x] **3.4** **Truyền tệp:** `FileTransferManager` + `DataServer` hỗ trợ batch/folder, chặn Path Traversal, `.part` Resume theo offset và xác thực SHA-256.
- [x] **3.5** **Remote Command:** Quản lý Preset Commands trong UI Cài đặt + công tắc Opt-in chạy lệnh One-shot có timeout.
- [x] **3.6** **Thông báo 2 chiều, Telemetry & Tìm điện thoại:** `DesktopNotificationBridge` (KDE `inline-reply`, `NotificationReplied`, `NotificationClosed`, `BecomeMonitor`) + `NotificationDeduplicator` + tab **Thông báo**; `spawn_telemetry_watcher` (`sysinfo`, chỉ chạy khi `pc_telemetry_live = true`) + `BatteryAlertTracker` (pin yếu ≤20% / đầy 100%); nút **Tìm điện thoại** trên UI & System Tray.

### Giai đoạn 4: Ứng dụng Android 12+ (Kotlin + Jetpack Compose) *(Hoàn thành)*
- [x] **4.1** Khởi tạo dự án Gradle/Android (`android/`) dùng chung `../../proto`, Compose Material 3, CameraX/MLKit quét QR, `AndroidKeyStore` ECDSA P-256 (`DIGEST_NONE`) + `X509ExtendedKeyManager`.
- [x] **4.2** Xây dựng **Foreground Service (`PhoneConnectService`)**: duy trì TLS 1.3 (`keepAlive` + `Ping` 30s), Auto-reconnect theo Wi-Fi, **Persistent Notification** (nút **"Gửi Clipboard"** & **"Gửi file"**), **Quick Settings Tile**, `ACTION_BATTERY_CHANGED` thụ động khi PC ở Tray, `PhoneNotificationListener` (lọc `GROUP_SUMMARY`/`ONGOING`, chống lặp, `RemoteInput` Inline Reply, đồng bộ xóa 2 chiều) và `FindPhoneController`/`FindPhoneActivity` (`AudioTrack` `USAGE_ALARM`, rung, đèn Flash).
- [x] **4.3** Xây dựng giao diện **Minimalist Accordion** 5 tab (**Trang chủ** · **Chuột** · **Media** · **Trình chiếu** · **Cài đặt**):
  * `TopAppBar` có chấm màu trạng thái kết nối.
  * **Trang chủ:** Tự ẩn ô Trạng thái/QR/LAN khi đã kết nối; accordion mở đơn (mặc định thu gọn) cho **Máy tính đã ghép đôi** (thu gọn chỉ hiện tên; bung ra hiện `IP:port`, **Thông số PC Live**, kết nối/hủy), **Chia sẻ Clipboard**, **Truyền tệp & Thư mục** (+ Share Sheet) và **Chạy lệnh hệ thống**.
  * **Chuột, Media, Trình chiếu:** Đầy đủ thao tác + tự động gửi `FeatureSubscription` (`media_live`, `pc_telemetry_live`, `input_active`) theo vòng đời màn hình (`ON_START`/`ON_STOP`).
  * **Cài đặt:** Quét QR, Quét LAN (`LanDiscovery` chỉ chạy khi ở tab này hoặc chưa kết nối), ghép PIN, cấp quyền *Truy cập thông báo* và bộ lọc ứng dụng.

### Giai đoạn 5: Tường lửa, Tự khởi động, Kiểm thử & Đóng gói *(Hoàn thành)*
- [x] **5.1** Tự khởi động cùng hệ điều hành: công tắc trong UI Settings + `systemd --user`/XDG Autostart (Fedora) và Registry Run/PowerShell (Windows 11).
- [x] **5.2** Script & hướng dẫn mở port (`5353/udp`, `45678/udp`, `45679/tcp`, `45680/tcp`) cho `firewalld` (Fedora) và Windows Defender Firewall.
- [x] **5.3** Kiểm thử thực tế trên Fedora KDE Wayland & điện thoại Android 12+ (TLS 1.3 mTLS, 9 tính năng, chế độ chạy ngầm & tự đóng phiên Remote Control).
- [x] **5.4** Đóng gói phát hành: `.rpm` (Fedora), cấu hình `.msi`/`.exe` (Windows 11), `app-release.apk` ký bằng Release Keystore riêng (Android).
