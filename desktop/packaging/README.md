# Hướng dẫn Tự khởi động & Cấu hình Tường lửa (Phone Connect)

## 1. Các cổng mạng cần mở trong LAN
| Cổng / Giao thức | Mục đích |
| :--- | :--- |
| `5353/udp` | mDNS / DNS-SD (`_phoneconnect._tcp.local.`) |
| `45678/udp` | UDP Broadcast Discovery fallback |
| `45679/tcp` | Control Channel (TLS 1.3 + `TCP_NODELAY`) |
| `45680/tcp` | Data Channel (TLS 1.3 File Transfer) |

---

## 2. Fedora KDE (Wayland)
### Mở port `firewalld`
```bash
chmod +x desktop/packaging/linux/firewalld-setup.sh
./desktop/packaging/linux/firewalld-setup.sh
```

### Tự khởi động cùng phiên đăng nhập
* **Cách 1 (Trong ứng dụng):** Mở tab **Cài đặt** trong Phone Connect → bật **Tự khởi động cùng hệ thống** (tạo `~/.config/autostart/phone-connect.desktop`).
* **Cách 2 (`systemd --user`):**
  ```bash
  chmod +x desktop/packaging/linux/install-autostart.sh
  ./desktop/packaging/linux/install-autostart.sh
  ```

---

## 3. Windows 11
### Mở port Windows Defender Firewall (PowerShell Administrator)
```powershell
powershell -ExecutionPolicy Bypass -File .\desktop\packaging\windows\firewall-setup.ps1
```

### Tự khởi động cùng Windows 11
* **Cách 1 (Trong ứng dụng):** Mở tab **Cài đặt** → bật **Tự khởi động cùng hệ thống**.
* **Cách 2 (PowerShell):**
  ```powershell
  powershell -ExecutionPolicy Bypass -File .\desktop\packaging\windows\autostart-setup.ps1 -ExePath "C:\Path\To\phone-connect-app.exe"
  ```

---

## 4. Đóng gói phát hành (Release Bundles)

### Fedora (`.rpm`)
```bash
cd desktop/app
npx --yes @tauri-apps/cli@2 build --bundles rpm
# Kết quả: desktop/target/release/bundle/rpm/Phone Connect-0.1.0-1.x86_64.rpm
```
Cài đặt trên Fedora:
```bash
sudo dnf install "./desktop/target/release/bundle/rpm/Phone Connect-0.1.0-1.x86_64.rpm"
```

### Windows 11 (`.msi` / `.exe` — chạy trên máy Windows 11 có Rust & Node.js)
```powershell
cd desktop\app
npx --yes @tauri-apps/cli@2 build --bundles msi,nsis
# Kết quả: desktop\target\release\bundle\msi\ và desktop\target\release\bundle\nsis\
```

### Android (`.apk`)
```bash
cd android
./gradlew :app:assembleRelease
# Kết quả: android/app/build/outputs/apk/release/app-release.apk
```

