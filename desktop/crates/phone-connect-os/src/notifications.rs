use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use phone_connect_core::config::now_ms;
use phone_connect_core::file_transfer::sha256_bytes;
use phone_connect_core::proto::{
    envelope, Envelope, NotificationDismiss, NotificationEvent, NotificationReplyRequest,
};
use tokio::sync::{broadcast, Mutex};

const DEDUP_WINDOW: Duration = Duration::from_secs(60);

/// Deduplicates notifications by `(notification_key, content_sha256)` within a sliding
/// window and suppresses Echo Loops (notifications originating from this device).
#[derive(Debug, Default)]
pub struct NotificationDeduplicator {
    seen: Mutex<HashMap<String, (String, Instant)>>,
}

impl NotificationDeduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn compute_content_hash(title: &str, text: &str) -> String {
        let combined = format!("{title}\n{text}");
        sha256_bytes(combined.as_bytes())
    }

    /// Returns `true` if this notification is new and should be processed/displayed;
    /// returns `false` if it is a duplicate or an echo of our own device.
    pub async fn accept(
        &self,
        local_device_id: &str,
        event: &NotificationEvent,
        blocked_apps: &[String],
    ) -> bool {
        if !event.origin_device_id.is_empty() && event.origin_device_id == local_device_id {
            return false;
        }
        if event.app_package.eq_ignore_ascii_case("com.phoneconnect")
            || event.app_name.eq_ignore_ascii_case("Phone Connect")
        {
            return false;
        }
        if blocked_apps.iter().any(|b| {
            b.eq_ignore_ascii_case(&event.app_package) || b.eq_ignore_ascii_case(&event.app_name)
        }) {
            return false;
        }

        let hash = if event.content_sha256.is_empty() {
            Self::compute_content_hash(&event.title, &event.text)
        } else {
            event.content_sha256.to_ascii_lowercase()
        };

        let now = Instant::now();
        let mut guard = self.seen.lock().await;
        guard.retain(|_, (_, ts)| now.duration_since(*ts) <= DEDUP_WINDOW);

        if let Some((prev_hash, _)) = guard.get(&event.notification_key) {
            if prev_hash == &hash {
                return false;
            }
        }
        guard.insert(event.notification_key.clone(), (hash, now));
        true
    }

    pub async fn forget(&self, key: &str) {
        self.seen.lock().await.remove(key);
    }
}

/// Native OS Notification Bridge for Desktop.
/// - On Fedora KDE: communicates directly with `org.freedesktop.Notifications` over D-Bus (`zbus`),
///   supporting KDE Plasma's native `inline-reply` action (Messenger/Zalo/SMS replies right from
///   the Plasma popup!) and 2-way dismissal via `NotificationClosed` signal.
pub struct DesktopNotificationBridge {
    #[cfg(target_os = "linux")]
    linux: linux_impl::LinuxNotificationBridge,
}

impl DesktopNotificationBridge {
    pub fn new(
        local_device_id: String,
        outbound_tx: broadcast::Sender<Envelope>,
        on_dismiss_local: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Arc<Self> {
        #[cfg(not(target_os = "linux"))]
        let _ = (local_device_id, outbound_tx, on_dismiss_local);

        Arc::new(Self {
            #[cfg(target_os = "linux")]
            linux: linux_impl::LinuxNotificationBridge::new(
                local_device_id,
                outbound_tx,
                on_dismiss_local,
            ),
        })
    }

    /// Displays an incoming Android notification via the native OS notification daemon.
    pub async fn show_phone_notification(&self, event: &NotificationEvent) {
        #[cfg(target_os = "linux")]
        {
            self.linux.show_phone_notification(event).await;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = event;
        }
    }

    /// Closes an active Desktop notification when dismissed on the phone.
    pub async fn close_by_key(&self, notification_key: &str) {
        #[cfg(target_os = "linux")]
        {
            self.linux.close_by_key(notification_key).await;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = notification_key;
        }
    }

    /// Starts background signal listeners (`NotificationReplied`, `NotificationClosed`)
    /// and best-effort PC -> Android desktop notification forwarding.
    pub fn start_listeners(self: &Arc<Self>, shutdown: tokio::sync::watch::Receiver<bool>) {
        #[cfg(target_os = "linux")]
        {
            self.linux.start_listeners(shutdown);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = shutdown;
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use futures_util_shim::StreamExt;
    use tokio::sync::watch;
    use tracing::{debug, info, warn};
    use zbus::zvariant::Value;
    use zbus::{Connection, Proxy};

    const NOTIF_DEST: &str = "org.freedesktop.Notifications";
    const NOTIF_PATH: &str = "/org/freedesktop/Notifications";
    const NOTIF_IFACE: &str = "org.freedesktop.Notifications";

    #[derive(Debug, Clone)]
    struct ActiveDesktopNotif {
        notification_key: String,
        reply_id: String,
    }

    pub struct LinuxNotificationBridge {
        local_device_id: String,
        outbound_tx: broadcast::Sender<Envelope>,
        on_dismiss_local: Arc<dyn Fn(String) + Send + Sync>,
        conn: Mutex<Option<Connection>>,
        by_desktop_id: Arc<Mutex<HashMap<u32, ActiveDesktopNotif>>>,
        by_key: Arc<Mutex<HashMap<String, u32>>>,
    }

    impl LinuxNotificationBridge {
        pub fn new(
            local_device_id: String,
            outbound_tx: broadcast::Sender<Envelope>,
            on_dismiss_local: Arc<dyn Fn(String) + Send + Sync>,
        ) -> Self {
            Self {
                local_device_id,
                outbound_tx,
                on_dismiss_local,
                conn: Mutex::new(None),
                by_desktop_id: Arc::new(Mutex::new(HashMap::new())),
                by_key: Arc::new(Mutex::new(HashMap::new())),
            }
        }

        async fn session_bus(&self) -> Option<Connection> {
            let mut guard = self.conn.lock().await;
            if let Some(c) = guard.as_ref() {
                return Some(c.clone());
            }
            match Connection::session().await {
                Ok(c) => {
                    *guard = Some(c.clone());
                    Some(c)
                }
                Err(e) => {
                    warn!(error = %e, "Failed to connect session D-Bus for notifications");
                    None
                }
            }
        }

        pub async fn show_phone_notification(&self, event: &NotificationEvent) {
            let Some(conn) = self.session_bus().await else {
                return;
            };
            let Ok(proxy) = Proxy::new(&conn, NOTIF_DEST, NOTIF_PATH, NOTIF_IFACE).await else {
                return;
            };

            let replaces_id = self
                .by_key
                .lock()
                .await
                .get(&event.notification_key)
                .copied()
                .unwrap_or(0);

            let summary = if event.app_name.is_empty() {
                event.title.clone()
            } else if event.title.is_empty() {
                event.app_name.clone()
            } else {
                format!("{}: {}", event.app_name, event.title)
            };

            let mut actions: Vec<&str> = Vec::new();
            if !event.reply_id.is_empty() {
                // KDE Plasma natively recognizes the "inline-reply" action key
                actions.push("inline-reply");
                actions.push("Trả lời");
            }

            let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
            hints.insert("x-phone-connect-origin", Value::from(event.origin_device_id.as_str()));
            if !event.reply_placeholder.is_empty() {
                hints.insert(
                    "x-kde-reply-placeholder-text",
                    Value::from(event.reply_placeholder.as_str()),
                );
            }

            let res: Result<u32, zbus::Error> = proxy
                .call(
                    "Notify",
                    &(
                        "Phone Connect",
                        replaces_id,
                        "phone",
                        summary.as_str(),
                        event.text.as_str(),
                        actions,
                        hints,
                        6000i32,
                    ),
                )
                .await;

            match res {
                Ok(desktop_id) => {
                    self.by_key
                        .lock()
                        .await
                        .insert(event.notification_key.clone(), desktop_id);
                    self.by_desktop_id.lock().await.insert(
                        desktop_id,
                        ActiveDesktopNotif {
                            notification_key: event.notification_key.clone(),
                            reply_id: event.reply_id.clone(),
                        },
                    );
                }
                Err(e) => {
                    warn!(error = %e, "org.freedesktop.Notifications.Notify failed");
                }
            }
        }

        pub async fn close_by_key(&self, notification_key: &str) {
            let desktop_id = self.by_key.lock().await.remove(notification_key);
            let Some(id) = desktop_id else {
                return;
            };
            self.by_desktop_id.lock().await.remove(&id);

            if let Some(conn) = self.session_bus().await {
                if let Ok(proxy) = Proxy::new(&conn, NOTIF_DEST, NOTIF_PATH, NOTIF_IFACE).await {
                    let _ = proxy.call_noreply("CloseNotification", &(id,)).await;
                }
            }
        }

        pub fn start_listeners(&self, shutdown: watch::Receiver<bool>) {
            // Listener 1: KDE NotificationReplied + NotificationClosed signals
            {
                let by_desktop_id = Arc::clone(&self.by_desktop_id);
                let by_key = Arc::clone(&self.by_key);
                let outbound_tx = self.outbound_tx.clone();
                let local_device_id = self.local_device_id.clone();
                let on_dismiss_local = Arc::clone(&self.on_dismiss_local);
                let mut rx = shutdown.clone();

                tokio::spawn(async move {
                    let Ok(conn) = Connection::session().await else {
                        return;
                    };
                    let Ok(proxy) = Proxy::new(&conn, NOTIF_DEST, NOTIF_PATH, NOTIF_IFACE).await else {
                        return;
                    };
                    let Ok(mut replied_stream) = proxy.receive_signal("NotificationReplied").await else {
                        return;
                    };
                    let Ok(mut closed_stream) = proxy.receive_signal("NotificationClosed").await else {
                        return;
                    };

                    info!("Listening for KDE Plasma NotificationReplied & NotificationClosed signals");

                    loop {
                        tokio::select! {
                            changed = rx.changed() => {
                                if changed.is_err() || *rx.borrow() {
                                    break;
                                }
                            }
                            Some(sig) = replied_stream.next() => {
                                if let Ok((desktop_id, reply_text)) = sig.body().deserialize::<(u32, String)>() {
                                    let entry = by_desktop_id.lock().await.get(&desktop_id).cloned();
                                    if let Some(active) = entry {
                                        if !active.reply_id.is_empty() && !reply_text.trim().is_empty() {
                                            info!(key = %active.notification_key, "Sending KDE inline reply to Android");
                                            let env = Envelope {
                                                id: now_ms(),
                                                timestamp_ms: now_ms(),
                                                payload: Some(envelope::Payload::NotificationReplyRequest(
                                                    NotificationReplyRequest {
                                                        reply_id: active.reply_id,
                                                        notification_key: active.notification_key,
                                                        reply_text,
                                                    },
                                                )),
                                            };
                                            let _ = outbound_tx.send(env);
                                        }
                                    }
                                }
                            }
                            Some(sig) = closed_stream.next() => {
                                if let Ok((desktop_id, reason)) = sig.body().deserialize::<(u32, u32)>() {
                                    if let Some(active) = by_desktop_id.lock().await.remove(&desktop_id) {
                                        by_key.lock().await.remove(&active.notification_key);
                                        // reason == 2 means explicitly dismissed by user (not expired=1)
                                        if reason == 2 {
                                            (on_dismiss_local)(active.notification_key.clone());
                                            let env = Envelope {
                                                id: now_ms(),
                                                timestamp_ms: now_ms(),
                                                payload: Some(envelope::Payload::NotificationDismiss(
                                                    NotificationDismiss {
                                                        notification_key: active.notification_key,
                                                        origin_device_id: local_device_id.clone(),
                                                    },
                                                )),
                                            };
                                            let _ = outbound_tx.send(env);
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
            }

            // Listener 2: Best-effort PC -> Android desktop notification monitor (D-Bus BecomeMonitor)
            {
                let outbound_tx = self.outbound_tx.clone();
                let local_device_id = self.local_device_id.clone();
                let mut rx = shutdown;

                tokio::spawn(async move {
                    let Ok(mon_conn) = Connection::session().await else {
                        return;
                    };
                    let Ok(dbus_proxy) = Proxy::new(
                        &mon_conn,
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus.Monitoring",
                    )
                    .await
                    else {
                        return;
                    };

                    let rules = vec![
                        "type='method_call',interface='org.freedesktop.Notifications',member='Notify'",
                    ];
                    if let Err(e) = dbus_proxy.call_noreply("BecomeMonitor", &(rules, 0u32)).await {
                        debug!(error = %e, "D-Bus BecomeMonitor not permitted; PC->Android auto-monitor disabled");
                        return;
                    }

                    info!("D-Bus PC -> Android notification monitor active");
                    let mut stream = zbus::MessageStream::from(&mon_conn);
                    let seq = AtomicU64::new(1);

                    loop {
                        tokio::select! {
                            changed = rx.changed() => {
                                if changed.is_err() || *rx.borrow() {
                                    break;
                                }
                            }
                            Some(Ok(msg)) = stream.next() => {
                                if outbound_tx.receiver_count() == 0 {
                                    continue;
                                }
                                let Ok((app_name, _replaces_id, _icon, summary, body, _actions, _hints, _timeout)) =
                                    msg.body().deserialize::<(
                                        String,
                                        u32,
                                        String,
                                        String,
                                        String,
                                        Vec<String>,
                                        HashMap<String, zbus::zvariant::OwnedValue>,
                                        i32,
                                    )>()
                                else {
                                    continue;
                                };

                                // Never echo our own notifications back to Android!
                                if app_name.eq_ignore_ascii_case("Phone Connect") {
                                    continue;
                                }
                                if summary.trim().is_empty() && body.trim().is_empty() {
                                    continue;
                                }

                                let hash = NotificationDeduplicator::compute_content_hash(&summary, &body);
                                let key = format!("pc:{}:{}", app_name, seq.fetch_add(1, Ordering::Relaxed));
                                let env = Envelope {
                                    id: now_ms(),
                                    timestamp_ms: now_ms(),
                                    payload: Some(envelope::Payload::NotificationEvent(NotificationEvent {
                                        notification_key: key,
                                        app_package: app_name.to_ascii_lowercase(),
                                        app_name,
                                        title: summary,
                                        text: body,
                                        content_sha256: hash,
                                        origin_device_id: local_device_id.clone(),
                                        posted_at_ms: now_ms(),
                                        reply_id: String::new(),
                                        reply_placeholder: String::new(),
                                        dismissible: true,
                                    })),
                                };
                                let _ = outbound_tx.send(env);
                            }
                        }
                    }
                });
            }
        }
    }

    /// Tiny trait extension so we don't need to pull in the full `futures` crate just for `.next()`.
    mod futures_util_shim {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        pub trait StreamExt: zbus::export::futures_core::Stream + Unpin {
            fn next(&mut self) -> NextFuture<'_, Self>
            where
                Self: Sized,
            {
                NextFuture(self)
            }
        }

        impl<T: zbus::export::futures_core::Stream + Unpin> StreamExt for T {}

        pub struct NextFuture<'a, S: Unpin>(&'a mut S);

        impl<S: zbus::export::futures_core::Stream + Unpin> Future for NextFuture<'_, S> {
            type Output = Option<S::Item>;
            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                Pin::new(&mut *self.0).poll_next(cx)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deduplicator_blocks_duplicates_echoes_and_muted_apps() {
        let dedup = NotificationDeduplicator::new();
        let blocked = vec!["com.spam.app".to_string()];

        let msg = NotificationEvent {
            notification_key: "0|com.facebook.orca|1".into(),
            app_package: "com.facebook.orca".into(),
            app_name: "Messenger".into(),
            title: "An".into(),
            text: "Alo rảnh không?".into(),
            content_sha256: NotificationDeduplicator::compute_content_hash("An", "Alo rảnh không?"),
            origin_device_id: "phone-1".into(),
            posted_at_ms: 1000,
            reply_id: "reply-1".into(),
            reply_placeholder: "Trả lời".into(),
            dismissible: true,
        };

        // First delivery passes
        assert!(dedup.accept("pc-1", &msg, &blocked).await);
        // Exact duplicate suppressed
        assert!(!dedup.accept("pc-1", &msg, &blocked).await);

        // Updated message on same key passes!
        let mut msg2 = msg.clone();
        msg2.text = "Đi cà phê không?".into();
        msg2.content_sha256 = NotificationDeduplicator::compute_content_hash("An", &msg2.text);
        assert!(dedup.accept("pc-1", &msg2, &blocked).await);

        // Echo from own device suppressed
        let mut echo = msg2.clone();
        echo.origin_device_id = "pc-1".into();
        assert!(!dedup.accept("pc-1", &echo, &blocked).await);

        // Blocked app suppressed
        let mut spam = msg2.clone();
        spam.notification_key = "0|com.spam.app|9".into();
        spam.app_package = "com.spam.app".into();
        assert!(!dedup.accept("pc-1", &spam, &blocked).await);
    }
}
