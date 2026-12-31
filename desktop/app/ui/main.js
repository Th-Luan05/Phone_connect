const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let qrTimer = null;
let qrExpiresAtMs = 0;

function setupTabs() {
  const buttons = document.querySelectorAll(".tab");
  buttons.forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      buttons.forEach((b) => b.classList.toggle("active", b === btn));
      document.querySelectorAll(".tab-panel").forEach((panel) => {
        panel.classList.toggle("active", panel.id === `tab-${target}`);
      });
    });
  });
}

function formatFingerprint(fp) {
  if (!fp) return "—";
  return fp.toUpperCase().match(/.{1,4}/g)?.join(" ") ?? fp;
}

function formatDate(ms) {
  try {
    return new Date(ms).toLocaleString("vi-VN");
  } catch {
    return String(ms);
  }
}

async function refreshStatus() {
  try {
    const status = await invoke("get_status");
    const dot = document.getElementById("status-dot");
    dot.classList.toggle("online", Boolean(status.connected_phone) || status.server_running);
    if (status.connected_phone) {
      document.getElementById("server-status").textContent =
        `Đã kết nối với ${status.connected_phone.device_name} (${status.connected_phone.peer_ip}) · TLS 1.3`;
    } else {
      document.getElementById("server-status").textContent = status.server_running
        ? `Đang phát tín hiệu chờ điện thoại kết nối (TLS 1.3 cổng ${status.control_port})`
        : "Dịch vụ chưa khởi động";
    }

    document.getElementById("device-name").textContent = status.device_name;
    document.getElementById("control-port").textContent = String(status.control_port);
    document.getElementById("data-port").textContent = String(status.data_port);
    document.getElementById("lan-ips").textContent = status.lan_ips.join(", ") || "—";
    document.getElementById("cert-fp").textContent = formatFingerprint(status.cert_fingerprint_sha256);

    document.getElementById("input-device-name").value = status.device_name;
    document.getElementById("input-download-dir").value = status.download_dir;
    document.getElementById("input-auto-mount").checked = status.auto_mount_storage !== false;
    document.getElementById("input-autostart").checked = Boolean(status.autostart_enabled);
    document.getElementById("input-allow-oneshot").checked = status.allow_oneshot_commands;

    renderTrustedDevices(status.trusted_devices || []);
    const presets = await invoke("list_preset_commands");
    renderPresets(presets || []);
    const tel = await invoke("get_phone_telemetry");
    renderPhoneTelemetry(tel);
    const storage = await invoke("get_storage_status");
    renderStorageStatus(storage);
    await refreshVfsCacheStats();
    await refreshNotifications();
  } catch (err) {
    document.getElementById("server-status").textContent = `Lỗi: ${err}`;
  }
}

function renderPresets(presets) {
  const container = document.getElementById("preset-list");
  if (!container) return;
  if (presets.length === 0) {
    container.innerHTML = `<p class="muted small">Chưa có lệnh định sẵn nào.</p>`;
    return;
  }
  container.innerHTML = "";
  presets.forEach((p) => {
    const row = document.createElement("div");
    row.className = "device-item";

    const info = document.createElement("div");
    const title = document.createElement("strong");
    title.textContent = `${p.name} (${p.command_id})`;
    const cmd = document.createElement("span");
    cmd.className = "muted small mono";
    cmd.textContent = `${p.program} ${(p.args || []).join(" ")}`.trim();
    info.append(title, cmd);

    const delBtn = document.createElement("button");
    delBtn.className = "btn btn-danger";
    delBtn.textContent = "Xóa";
    delBtn.addEventListener("click", async () => {
      const updated = await invoke("delete_preset_command", { commandId: p.command_id });
      renderPresets(updated);
    });

    row.append(info, delBtn);
    container.appendChild(row);
  });
}

async function addPreset(e) {
  e.preventDefault();
  const commandId = document.getElementById("preset-id").value.trim();
  const name = document.getElementById("preset-name").value.trim();
  const program = document.getElementById("preset-program").value.trim();
  const rawArgs = document.getElementById("preset-args").value.trim();
  const args = rawArgs ? rawArgs.split(/\s+/) : [];

  const updated = await invoke("add_preset_command", {
    commandId,
    name,
    description: "",
    program,
    args,
    requireConfirm: false,
  });
  renderPresets(updated);
  e.target.reset();
}

function renderTrustedDevices(devices) {
  const count = document.getElementById("trusted-count");
  const container = document.getElementById("trusted-list");
  count.textContent = String(devices.length);

  if (devices.length === 0) {
    container.innerHTML = `<p class="muted small">Chưa có thiết bị nào được ghép đôi.</p>`;
    return;
  }

  container.innerHTML = "";
  devices.forEach((dev) => {
    const row = document.createElement("div");
    row.className = "device-item";

    const info = document.createElement("div");
    const title = document.createElement("strong");
    title.textContent = dev.device_name;
    const meta = document.createElement("span");
    meta.className = "muted small mono";
    const ipPart = dev.last_known_ip ? ` · IP: ${dev.last_known_ip}` : "";
    meta.textContent = `${dev.cert_fingerprint_sha256.slice(0, 16)}…${ipPart} · Ghép đôi: ${formatDate(dev.paired_at_ms)}`;
    info.append(title, meta);

    const unpairBtn = document.createElement("button");
    unpairBtn.className = "btn btn-danger";
    unpairBtn.textContent = "Hủy ghép đôi";
    unpairBtn.addEventListener("click", async () => {
      await invoke("unpair_device", { deviceId: dev.device_id });
      await refreshStatus();
    });

    row.append(info, unpairBtn);
    container.appendChild(row);
  });
}

function stopQrCountdown() {
  if (qrTimer) {
    clearInterval(qrTimer);
    qrTimer = null;
  }
  document.getElementById("qr-countdown").textContent = "";
}

function startQrCountdown(expiresAtMs) {
  stopQrCountdown();
  qrExpiresAtMs = expiresAtMs;
  const el = document.getElementById("qr-countdown");

  const tick = () => {
    const remainSec = Math.max(0, Math.ceil((qrExpiresAtMs - Date.now()) / 1000));
    if (remainSec <= 0) {
      stopQrCountdown();
      el.textContent = "Mã QR đã hết hạn. Vui lòng tạo mã mới.";
      document.getElementById("btn-cancel-qr").classList.add("hidden");
      return;
    }
    el.textContent = `Hết hạn sau ${remainSec} giây`;
  };

  tick();
  qrTimer = setInterval(tick, 1000);
}

async function generateQr() {
  try {
    const result = await invoke("start_qr_pairing");
    const box = document.getElementById("qr-container");
    box.innerHTML = result.svg;
    document.getElementById("btn-cancel-qr").classList.remove("hidden");
    startQrCountdown(result.payload.expires_at_ms);
  } catch (err) {
    document.getElementById("qr-container").textContent = `Không tạo được mã QR: ${err}`;
  }
}

async function cancelQr() {
  await invoke("cancel_qr_pairing");
  stopQrCountdown();
  document.getElementById("qr-container").innerHTML = `<span class="muted small">Đã hủy mã QR.</span>`;
  document.getElementById("btn-cancel-qr").classList.add("hidden");
}

function showPinBanner(payload) {
  document.getElementById("pin-device-info").textContent =
    `Thiết bị "${payload.device_name}" (${payload.cert_fingerprint_sha256.slice(0, 12)}…) muốn ghép đôi.`;
  document.getElementById("pin-code").textContent = payload.sas_pin;
  document.getElementById("pin-banner").classList.remove("hidden");
}

async function respondPin(approved) {
  document.getElementById("pin-banner").classList.add("hidden");
  await invoke("respond_pin_pairing", { approved });
  await refreshStatus();
}

async function saveSettings(e) {
  e.preventDefault();
  const msg = document.getElementById("settings-msg");
  try {
    await invoke("update_settings", {
      deviceName: document.getElementById("input-device-name").value.trim(),
      downloadDir: document.getElementById("input-download-dir").value.trim(),
      allowOneshotCommands: document.getElementById("input-allow-oneshot").checked,
      autostartEnabled: document.getElementById("input-autostart").checked,
      autoMountStorage: document.getElementById("input-auto-mount").checked,
    });
    msg.textContent = "Đã lưu cài đặt.";
    await refreshStatus();
  } catch (err) {
    msg.textContent = `Lỗi: ${err}`;
  }
}

function formatBytesGb(bytes) {
  if (!bytes || bytes <= 0) return "0 GB";
  return `${(bytes / (1024 ** 3)).toFixed(1)} GB`;
}

function renderPhoneTelemetry(t) {
  const badge = document.getElementById("phone-battery-badge");
  if (!t) {
    badge.textContent = "Chưa có dữ liệu";
    document.getElementById("phone-battery").textContent = "—";
    document.getElementById("phone-wifi").textContent = "—";
    document.getElementById("phone-ram").textContent = "—";
    return;
  }
  const chargeText = t.is_charging ? "Đang sạc" : "Đang dùng pin";
  badge.textContent = `${t.battery_percent}% · ${chargeText}`;
  document.getElementById("phone-battery").textContent = `${t.battery_percent}% (${chargeText})`;
  document.getElementById("phone-wifi").textContent = t.wifi_ssid
    ? `${t.wifi_ssid} (${t.wifi_rssi_dbm} dBm)`
    : `${t.wifi_rssi_dbm} dBm`;
  const usedBytes = Math.max(0, (t.ram_total_bytes || 0) - (t.ram_free_bytes || 0));
  document.getElementById("phone-ram").textContent =
    `Đã dùng ${formatBytesGb(usedBytes)} / ${formatBytesGb(t.ram_total_bytes)} (trống ${formatBytesGb(t.ram_free_bytes)})`;
}

async function ringPhone() {
  const msg = document.getElementById("find-phone-msg");
  const enableFlash = document.getElementById("input-find-flash").checked;
  try {
    await invoke("ring_phone", { enableFlash });
    msg.textContent = "Đã gửi lệnh đổ chuông tới điện thoại…";
    document.getElementById("btn-stop-ring").classList.remove("hidden");
  } catch (err) {
    msg.textContent = `Lỗi: ${err}`;
  }
}

async function stopRingPhone() {
  const msg = document.getElementById("find-phone-msg");
  try {
    await invoke("stop_ring_phone");
    msg.textContent = "Đã gửi lệnh dừng chuông.";
    document.getElementById("btn-stop-ring").classList.add("hidden");
  } catch (err) {
    msg.textContent = `Lỗi: ${err}`;
  }
}

async function refreshNotifications() {
  try {
    const list = (await invoke("list_notifications")) || [];
    const blocked = (await invoke("list_blocked_notification_apps")) || [];
    renderNotifications(list);
    renderBlockedApps(blocked);
  } catch (err) {
    console.error("refreshNotifications failed", err);
  }
}

function renderNotifications(list) {
  const badge = document.getElementById("notif-tab-badge");
  const container = document.getElementById("notification-list");
  badge.textContent = String(list.length);

  if (list.length === 0) {
    container.innerHTML = `<p class="muted small">Chưa có thông báo nào từ điện thoại.</p>`;
    return;
  }

  container.innerHTML = "";
  list.forEach((n) => {
    const card = document.createElement("div");
    card.className = "device-item";
    card.style.flexDirection = "column";
    card.style.alignItems = "stretch";

    const topRow = document.createElement("div");
    topRow.style.display = "flex";
    topRow.style.justifyContent = "space-between";
    topRow.style.alignItems = "flex-start";
    topRow.style.gap = "12px";

    const info = document.createElement("div");
    const appLabel = document.createElement("span");
    appLabel.className = "badge";
    appLabel.textContent = n.app_name || n.app_package;

    const title = document.createElement("strong");
    title.style.marginTop = "6px";
    title.textContent = n.title || "(Không tiêu đề)";

    const body = document.createElement("p");
    body.className = "muted small";
    body.style.marginTop = "2px";
    body.textContent = n.text;

    info.append(appLabel, title, body);

    const actions = document.createElement("div");
    actions.className = "btn-row";

    const muteBtn = document.createElement("button");
    muteBtn.className = "btn btn-secondary";
    muteBtn.textContent = "Chặn app";
    muteBtn.addEventListener("click", async () => {
      await invoke("toggle_blocked_notification_app", {
        appId: n.app_package || n.app_name,
        blocked: true,
      });
      await invoke("dismiss_notification", { notificationKey: n.notification_key });
      await refreshNotifications();
    });

    const dismissBtn = document.createElement("button");
    dismissBtn.className = "btn btn-danger";
    dismissBtn.textContent = "Xóa";
    dismissBtn.addEventListener("click", async () => {
      await invoke("dismiss_notification", { notificationKey: n.notification_key });
      await refreshNotifications();
    });

    actions.append(muteBtn, dismissBtn);
    topRow.append(info, actions);
    card.appendChild(topRow);

    if (n.reply_id) {
      const replyForm = document.createElement("form");
      replyForm.className = "btn-row";
      replyForm.style.marginTop = "10px";

      const input = document.createElement("input");
      input.type = "text";
      input.placeholder = n.reply_placeholder || "Nhập câu trả lời nhanh…";
      input.style.flex = "1";
      input.style.background = "var(--bg)";
      input.style.color = "var(--text)";
      input.style.border = "1px solid var(--border)";
      input.style.borderRadius = "8px";
      input.style.padding = "7px 10px";

      const sendBtn = document.createElement("button");
      sendBtn.type = "submit";
      sendBtn.className = "btn btn-primary";
      sendBtn.textContent = "Trả lời";

      replyForm.addEventListener("submit", async (e) => {
        e.preventDefault();
        const text = input.value.trim();
        if (!text) return;
        const msgEl = document.getElementById("notif-status-msg");
        try {
          await invoke("reply_notification", {
            replyId: n.reply_id,
            notificationKey: n.notification_key,
            replyText: text,
          });
          input.value = "";
          msgEl.textContent = `Đã gửi trả lời tới ${n.app_name || n.title}…`;
        } catch (err) {
          msgEl.textContent = `Lỗi gửi trả lời: ${err}`;
        }
      });

      replyForm.append(input, sendBtn);
      card.appendChild(replyForm);
    }

    container.appendChild(card);
  });
}

function renderBlockedApps(apps) {
  const container = document.getElementById("blocked-apps-list");
  if (!container) return;
  if (apps.length === 0) {
    container.innerHTML = `<p class="muted small">Chưa chặn ứng dụng nào.</p>`;
    return;
  }
  container.innerHTML = "";
  apps.forEach((appId) => {
    const row = document.createElement("div");
    row.className = "device-item";

    const label = document.createElement("span");
    label.className = "mono small";
    label.textContent = appId;

    const btn = document.createElement("button");
    btn.className = "btn btn-secondary";
    btn.textContent = "Bỏ chặn";
    btn.addEventListener("click", async () => {
      await invoke("toggle_blocked_notification_app", { appId, blocked: false });
      await refreshNotifications();
    });

    row.append(label, btn);
    container.appendChild(row);
  });
}

async function sendTestNotificationToPhone() {
  const msgEl = document.getElementById("notif-status-msg");
  try {
    await invoke("send_test_notification_to_phone", {
      title: "Thử đồng bộ từ PC",
      text: "Thông báo này được gửi từ Phone Connect Desktop!",
    });
    msgEl.textContent = "Đã gửi thông báo thử sang điện thoại.";
  } catch (err) {
    msgEl.textContent = `Lỗi: ${err}`;
  }
}

function renderStorageStatus(st) {
  const badge = document.getElementById("storage-status-badge");
  const mountPointEl = document.getElementById("storage-mount-point");
  const rootsEl = document.getElementById("storage-roots");
  const msgEl = document.getElementById("storage-status-msg");
  const unmountBtn = document.getElementById("btn-storage-unmount");
  if (!badge) return;

  if (!st || !st.mounted) {
    badge.textContent = st && st.available_on_phone ? "Sẵn sàng gắn" : "Chưa gắn";
    mountPointEl.textContent = "—";
    unmountBtn.classList.add("hidden");
  } else {
    badge.textContent = st.read_only ? "Đã gắn (Chỉ đọc)" : "Đã gắn (Đọc & Ghi)";
    mountPointEl.textContent = st.mount_point || "—";
    unmountBtn.classList.remove("hidden");
  }

  if (st && st.roots && st.roots.length > 0) {
    rootsEl.textContent = st.roots
      .map((r) => `${r.name}: trống ${formatBytesGb(r.available_bytes)} / ${formatBytesGb(r.total_bytes)}`)
      .join(" · ");
  } else {
    rootsEl.textContent = "—";
  }

  if (st && st.last_error) {
    msgEl.textContent = st.last_error;
  } else if (st && st.mounted) {
    msgEl.textContent = "Đã hiện trong thanh bên Places của Dolphin (hoặc ổ đĩa File Explorer).";
  } else {
    msgEl.textContent = "";
  }
}

async function sendConnectSignal() {
  const statusEl = document.getElementById("server-status");
  try {
    const msg = await invoke("send_connect_signal");
    statusEl.textContent = msg;
  } catch (err) {
    statusEl.textContent = `Gửi tín hiệu kết nối thất bại: ${err}`;
  }
}

async function openPhoneStorage() {
  const msgEl = document.getElementById("storage-status-msg");
  try {
    await invoke("open_phone_storage");
    const st = await invoke("get_storage_status");
    renderStorageStatus(st);
  } catch (err) {
    if (msgEl) msgEl.textContent = `Không mở được bộ nhớ ĐT: ${err}`;
  }
}

async function mountPhoneStorage() {
  const msgEl = document.getElementById("storage-status-msg");
  try {
    const st = await invoke("mount_phone_storage");
    renderStorageStatus(st);
  } catch (err) {
    if (msgEl) msgEl.textContent = `Không gắn được ổ đĩa: ${err}`;
  }
}

async function unmountPhoneStorage() {
  const msgEl = document.getElementById("storage-status-msg");
  try {
    const st = await invoke("unmount_phone_storage");
    renderStorageStatus(st);
  } catch (err) {
    if (msgEl) msgEl.textContent = `Lỗi tháo ổ đĩa: ${err}`;
  }
}

function formatBytesMb(bytes) {
  if (!bytes || bytes <= 0) return "0 MB";
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 ** 2)).toFixed(1)} MB`;
}

async function refreshVfsCacheStats() {
  const badge = document.getElementById("vfs-cache-badge");
  const dirEl = document.getElementById("vfs-cache-dir");
  if (!badge) return;
  try {
    const stats = await invoke("get_vfs_cache_stats");
    badge.textContent = `${stats.file_count} tệp · ${formatBytesMb(stats.total_bytes)}`;
    if (dirEl) dirEl.textContent = stats.cache_dir || "—";
  } catch (err) {
    badge.textContent = "—";
  }
}

async function clearVfsCache() {
  const msgEl = document.getElementById("vfs-cache-msg");
  try {
    const stats = await invoke("clear_vfs_cache");
    const badge = document.getElementById("vfs-cache-badge");
    if (badge) badge.textContent = `${stats.file_count} tệp · ${formatBytesMb(stats.total_bytes)}`;
    if (msgEl) msgEl.textContent = "Đã xóa sạch bộ nhớ tạm.";
  } catch (err) {
    if (msgEl) msgEl.textContent = `Lỗi xóa bộ nhớ tạm: ${err}`;
  }
}

async function sendClipboardToPhone() {
  const statusEl = document.getElementById("server-status");
  try {
    const msg = await invoke("send_clipboard_to_phone");
    statusEl.textContent = msg;
  } catch (err) {
    statusEl.textContent = `Gửi Clipboard thất bại: ${err}`;
  }
}

window.addEventListener("DOMContentLoaded", async () => {
  setupTabs();
  document.getElementById("btn-connect-now").addEventListener("click", sendConnectSignal);
  document.getElementById("btn-open-storage").addEventListener("click", openPhoneStorage);
  document.getElementById("btn-storage-open").addEventListener("click", openPhoneStorage);
  document.getElementById("btn-storage-mount").addEventListener("click", mountPhoneStorage);
  document.getElementById("btn-storage-unmount").addEventListener("click", unmountPhoneStorage);
  document.getElementById("btn-clear-vfs-cache").addEventListener("click", clearVfsCache);
  document.getElementById("btn-send-clipboard").addEventListener("click", sendClipboardToPhone);
  document.getElementById("btn-ring-phone").addEventListener("click", ringPhone);
  document.getElementById("btn-stop-ring").addEventListener("click", stopRingPhone);
  document.getElementById("btn-test-notif-phone").addEventListener("click", sendTestNotificationToPhone);
  document.getElementById("btn-refresh").addEventListener("click", refreshStatus);
  document.getElementById("btn-generate-qr").addEventListener("click", generateQr);
  document.getElementById("btn-cancel-qr").addEventListener("click", cancelQr);
  document.getElementById("btn-pin-approve").addEventListener("click", () => respondPin(true));
  document.getElementById("btn-pin-reject").addEventListener("click", () => respondPin(false));
  document.getElementById("settings-form").addEventListener("submit", saveSettings);
  document.getElementById("preset-form").addEventListener("submit", addPreset);

  await listen("pin-approval-requested", (event) => showPinBanner(event.payload));
  await listen("trusted-devices-changed", () => refreshStatus());
  await listen("connection-status-changed", () => refreshStatus());
  await listen("storage-status-changed", (event) => renderStorageStatus(event.payload));
  await listen("phone-telemetry-updated", (event) => renderPhoneTelemetry(event.payload));
  await listen("notifications-changed", () => refreshNotifications());
  await listen("notification-reply-result", (event) => {
    const res = event.payload;
    const msgEl = document.getElementById("notif-status-msg");
    msgEl.textContent = res.success
      ? "Điện thoại đã gửi câu trả lời thành công!"
      : `Không thể gửi trả lời: ${res.error_message}`;
  });
  await listen("find-phone-status", (event) => {
    const ringing = Boolean(event.payload);
    document.getElementById("btn-stop-ring").classList.toggle("hidden", !ringing);
    document.getElementById("find-phone-msg").textContent = ringing
      ? "Điện thoại đang đổ chuông…"
      : "Điện thoại đã dừng chuông.";
  });

  await refreshStatus();
});
