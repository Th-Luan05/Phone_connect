# Phone Connect

Ứng dụng kết nối điện thoại Android với máy tính trong cùng mạng LAN. Repo gồm ứng dụng Android (Kotlin/Jetpack Compose), ứng dụng Desktop (Rust/Tauri) và schema Protocol Buffers dùng chung.

## Tính năng

- Kết nối thiết bị qua LAN, tìm kiếm bằng mDNS và UDP broadcast.
- Điều khiển chuột, trình chiếu và media từ điện thoại.
- Đồng bộ clipboard, thông báo và telemetry; truyền tệp giữa hai thiết bị.
- Giao tiếp được mã hóa bằng TLS 1.3 sau khi ghép đôi.

## Cấu trúc repo

```text
.
├── android/                 # Ứng dụng Android
├── desktop/                 # Rust workspace và ứng dụng Tauri
│   ├── app/                 # Desktop UI và Tauri shell
│   ├── crates/              # Thư viện dùng chung và tích hợp hệ điều hành
│   └── packaging/           # Script tường lửa, tự khởi động, hướng dẫn đóng gói
└── proto/                   # Schema Protobuf dùng chung Android/Desktop
```

## Yêu cầu

- Git và kết nối Internet để tải các dependency lần đầu.
- Android: Android SDK Platform 36; Gradle Wrapper sẽ tải Gradle và JDK 25 theo cấu hình repo. Thiết bị hoặc emulator cần Android 12 (API 31) trở lên để chạy app.
- Desktop: Rust stable toolchain và `protoc` trong `PATH` (dùng để sinh mã Rust từ schema Protobuf).
- Linux Desktop: cài các gói phát triển GTK/WebKitGTK 4.1, AppIndicator, librsvg, OpenSSL, `pkg-config`, compiler C/C++ và `patchelf` theo distro. Để đóng gói bằng Tauri CLI cần thêm Node.js/npm.
- Windows Desktop: build trên Windows với Rust stable; cài Microsoft C++ Build Tools và WebView2 Runtime theo yêu cầu của Tauri. Để đóng gói bằng Tauri CLI cần thêm Node.js/npm.

## Lấy mã nguồn

```bash
git clone https://github.com/Th-Luan05/Phone_connect
cd Phone_connect
```

Nếu đã tải source dạng ZIP, giải nén rồi mở terminal tại thư mục chứa README này. Các file `build/`, `target/`, Gradle cache và cấu hình Android SDK theo máy không nằm trong Git; chúng được tạo lại hoặc cấu hình trên máy mới.

## Build Android

Cài Android SDK Platform 36 bằng Android Studio SDK Manager. Mở project bằng Android Studio để tạo `android/local.properties`, hoặc đặt `sdk.dir` trỏ tới Android SDK trên máy hiện tại. File này không được commit vì đường dẫn SDK khác nhau giữa các máy.

Linux/macOS:

```bash
cd android
./gradlew :app:assembleDebug
```

Windows PowerShell:

```powershell
cd android
.\gradlew.bat :app:assembleDebug
```

APK debug được tạo tại `android/app/build/outputs/apk/debug/app-debug.apk`. Để cài lên thiết bị đã bật USB debugging, có thể dùng `adb install -r app/build/outputs/apk/debug/app-debug.apk` sau khi chuyển vào thư mục `android/`.

Build APK release:

```bash
cd android
./gradlew :app:assembleRelease
```

APK release nằm tại `android/app/build/outputs/apk/release/app-release.apk`. Keystore release không được lưu trong Git. Nếu không có `android/release-keystore.jks`, cấu hình hiện tại ký artifact release bằng debug key; không dùng artifact đó để phát hành cập nhật cần giữ nguyên chữ ký.

## Build Desktop

Đảm bảo `rustc`, `cargo` và `protoc` đã cài đặt. Từ thư mục repo:

```bash
cd desktop
cargo check --workspace --locked
cargo test --workspace --locked
cargo run --locked -p phone-connect-app
```

Lệnh `cargo run` chạy ứng dụng Desktop ở chế độ phát triển. Để tạo gói cài đặt bằng Tauri CLI, cài Node.js/npm và chạy trên hệ điều hành đích:

Fedora/Linux:

```bash
cd desktop/app
npx --yes @tauri-apps/cli@2 build --bundles rpm
```

Windows PowerShell:

```powershell
cd desktop\app
npx --yes @tauri-apps/cli@2 build --bundles msi,nsis
```

Các artifact Desktop được tạo dưới `desktop/target/`. Xem [hướng dẫn đóng gói, cấu hình tường lửa và tự khởi động](desktop/packaging/README.md) để biết thêm chi tiết.

## Cổng mạng LAN

| Cổng | Giao thức | Mục đích |
| --- | --- | --- |
| `5353` | UDP | mDNS/DNS-SD |
| `45678` | UDP | Tìm thiết bị dự phòng bằng broadcast |
| `45679` | TCP | Kênh điều khiển TLS |
| `45680` | TCP | Kênh truyền tệp TLS |

Cho phép các cổng này trong firewall của máy tính nếu firewall chặn kết nối giữa thiết bị trong LAN. Script cấu hình có trong `desktop/packaging/linux/` và `desktop/packaging/windows/`.

## Ghi chú

- `proto/phone_connect.proto` là schema nguồn dùng chung; mã Protobuf được sinh trong quá trình build, không cần commit mã sinh tự động.
- Dependency Rust được khóa bằng `desktop/Cargo.lock`; Gradle Wrapper và version catalog Android cũng được commit để tái tạo build.
- [Application Development Plan.md](Application%20Development%20Plan.md) mô tả chi tiết kiến trúc và chức năng dự án.
