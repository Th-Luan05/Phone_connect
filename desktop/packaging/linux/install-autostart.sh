#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_BIN="${1:-$(command -v phone-connect-app || true)}"

if [[ -z "$APP_BIN" ]]; then
  DEFAULT_RELEASE="$SCRIPT_DIR/../../target/release/phone-connect-app"
  if [[ -x "$DEFAULT_RELEASE" ]]; then
    APP_BIN="$DEFAULT_RELEASE"
  else
    echo "Chưa tìm thấy binary phone-connect-app. Hãy build release trước hoặc truyền đường dẫn binary làm tham số."
    exit 1
  fi
fi

mkdir -p "$HOME/.local/bin" "$HOME/.config/systemd/user"
ln -sf "$APP_BIN" "$HOME/.local/bin/phone-connect-app"
cp "$SCRIPT_DIR/phone-connect.service" "$HOME/.config/systemd/user/phone-connect.service"

systemctl --user daemon-reload
systemctl --user enable --now phone-connect.service

echo "Đã bật tự khởi động phone-connect.service (systemd --user)."
