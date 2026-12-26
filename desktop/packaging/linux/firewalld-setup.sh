#!/usr/bin/env bash
set -euo pipefail

# Mở các port cần thiết cho Phone Connect trên Fedora (firewalld):
# - 45678/udp: Discovery fallback (UDP Broadcast)
# - 45679/tcp: Control Channel (TLS 1.3 + TCP_NODELAY)
# - 45680/tcp: Data Channel (TLS 1.3 File Transfer)
# - mdns (5353/udp): Tìm kiếm thiết bị tự động trong mạng LAN

if ! command -v firewall-cmd >/dev/null 2>&1; then
  echo "Không tìm thấy firewall-cmd. Vui lòng kiểm tra firewalld đã được cài đặt chưa."
  exit 1
fi

ZONE=$(firewall-cmd --get-default-zone)
echo "Đang cấu hình firewalld trên zone mặc định: $ZONE"

sudo firewall-cmd --zone="$ZONE" --permanent --add-service=mdns
sudo firewall-cmd --zone="$ZONE" --permanent --add-port=45678/udp
sudo firewall-cmd --zone="$ZONE" --permanent --add-port=45679/tcp
sudo firewall-cmd --zone="$ZONE" --permanent --add-port=45680/tcp
sudo firewall-cmd --reload

echo "Đã mở port thành công! Danh sách port đang mở:"
sudo firewall-cmd --zone="$ZONE" --list-ports
