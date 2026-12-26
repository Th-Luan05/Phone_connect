package com.phoneconnect.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import androidx.core.app.NotificationCompat
import com.phoneconnect.PhoneConnectApp
import com.phoneconnect.data.TlsIdentity
import com.phoneconnect.proto.v1.NotificationEvent
import com.phoneconnect.proto.v1.NotificationReplyRequest
import com.phoneconnect.proto.v1.NotificationReplyResponse
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

class PhoneNotificationListener : NotificationListenerService() {
    override fun onListenerConnected() {
        super.onListenerConnected()
        activeService = this
        Log.i(TAG, "NotificationListenerService connected")
    }

    override fun onListenerDisconnected() {
        if (activeService === this) {
            activeService = null
        }
        super.onListenerDisconnected()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        if (sbn == null) return
        val pkg = sbn.packageName ?: return
        // Never echo our own app's notifications (Foreground Service, PC->Android notifications)
        if (pkg == packageName) return

        val notif = sbn.notification ?: return
        val flags = notif.flags
        // Skip summary headers, ongoing background progress/media notifications
        if ((flags and Notification.FLAG_GROUP_SUMMARY) != 0) return
        if ((flags and Notification.FLAG_ONGOING_EVENT) != 0) return
        if ((flags and Notification.FLAG_FOREGROUND_SERVICE) != 0) return

        val app = application as? PhoneConnectApp ?: return
        val appName = resolveAppName(pkg)
        recordSeenApp(pkg, appName)

        if (app.prefs.getBlockedNotificationPackages().contains(pkg)) {
            return
        }

        val extras = notif.extras ?: Bundle.EMPTY
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.trim().orEmpty()
        val bigText = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString()?.trim()
        val normalText = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString()?.trim()
        val text = (if (!bigText.isNullOrEmpty()) bigText else normalText).orEmpty()
        if (title.isEmpty() && text.isEmpty()) return

        val contentHash = TlsIdentity.sha256Hex("$title\n$text".toByteArray(Charsets.UTF_8))
        val now = System.currentTimeMillis()
        val prev = seenHashes[sbn.key]
        if (prev != null && prev.first == contentHash && (now - prev.second) < DEDUP_WINDOW_MS) {
            return
        }
        seenHashes[sbn.key] = contentHash to now

        // Extract inline Reply action (RemoteInput + PendingIntent) for Messenger, Zalo, SMS, etc.
        val replyAction = extractReplyAction(notif)
        var replyId = ""
        var replyPlaceholder = ""
        if (replyAction != null) {
            // Remove older pending reply for this notification key
            pendingReplies.entries.removeIf { it.value.sbnKey == sbn.key }
            replyId = UUID.randomUUID().toString()
            replyPlaceholder = replyAction.placeholder
            pendingReplies[replyId] = PendingReply(
                sbnKey = sbn.key,
                actionIntent = replyAction.actionIntent,
                remoteInputs = replyAction.remoteInputs,
                compatRemoteInputs = replyAction.compatRemoteInputs,
            )
        }

        val event = NotificationEvent.newBuilder()
            .setNotificationKey(sbn.key)
            .setAppPackage(pkg)
            .setAppName(appName)
            .setTitle(title)
            .setText(text)
            .setContentSha256(contentHash)
            .setOriginDeviceId(app.prefs.deviceId)
            .setPostedAtMs(sbn.postTime)
            .setReplyId(replyId)
            .setReplyPlaceholder(replyPlaceholder)
            .setDismissible(sbn.isClearable)
            .build()

        app.controlClient.sendNotificationEvent(event)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification?) {
        if (sbn == null) return
        if (sbn.packageName == packageName) return
        seenHashes.remove(sbn.key)
        pendingReplies.entries.removeIf { it.value.sbnKey == sbn.key }

        val app = application as? PhoneConnectApp ?: return
        app.controlClient.sendNotificationDismiss(sbn.key)
    }

    private fun resolveAppName(pkg: String): String {
        return runCatching {
            val info = packageManager.getApplicationInfo(pkg, 0)
            packageManager.getApplicationLabel(info).toString()
        }.getOrDefault(pkg)
    }

    private data class ExtractedReply(
        val actionIntent: PendingIntent,
        val remoteInputs: Array<RemoteInput>?,
        val compatRemoteInputs: Array<androidx.core.app.RemoteInput>?,
        val placeholder: String,
    )

    private fun extractReplyAction(notif: Notification): ExtractedReply? {
        // 1. Standard Android Notification.Action with RemoteInput (Messenger, Zalo, Telegram, SMS)
        notif.actions?.forEach { action ->
            val inputs = action.remoteInputs
            val intent = action.actionIntent
            if (intent != null && !inputs.isNullOrEmpty()) {
                val freeForm = inputs.firstOrNull { it.allowFreeFormInput }
                if (freeForm != null) {
                    return ExtractedReply(
                        actionIntent = intent,
                        remoteInputs = inputs,
                        compatRemoteInputs = null,
                        placeholder = freeForm.label?.toString() ?: "Trả lời…",
                    )
                }
            }
        }

        // 2. Fallback: WearableExtender actions (some chat apps attach reply action here)
        val wearable = NotificationCompat.WearableExtender(notif)
        wearable.actions.forEach { action ->
            val inputs = action.remoteInputs
            val intent = action.actionIntent
            if (intent != null && !inputs.isNullOrEmpty()) {
                val freeForm = inputs.firstOrNull { it.allowFreeFormInput }
                if (freeForm != null) {
                    return ExtractedReply(
                        actionIntent = intent,
                        remoteInputs = null,
                        compatRemoteInputs = inputs,
                        placeholder = freeForm.label?.toString() ?: "Trả lời…",
                    )
                }
            }
        }

        return null
    }

    private data class PendingReply(
        val sbnKey: String,
        val actionIntent: PendingIntent,
        val remoteInputs: Array<RemoteInput>?,
        val compatRemoteInputs: Array<androidx.core.app.RemoteInput>?,
    )

    companion object {
        private const val TAG = "PhoneNotifListener"
        private const val PC_NOTIF_CHANNEL_ID = "phone_connect_pc_notifs"
        private const val PC_NOTIF_ID = 3003
        private const val DEDUP_WINDOW_MS = 60_000L

        @Volatile
        private var activeService: PhoneNotificationListener? = null

        private val seenHashes = ConcurrentHashMap<String, Pair<String, Long>>()
        private val pendingReplies = ConcurrentHashMap<String, PendingReply>()
        private val seenAppsMap = ConcurrentHashMap<String, String>()
        private val _seenApps = MutableStateFlow<List<Pair<String, String>>>(emptyList())
        val seenApps: StateFlow<List<Pair<String, String>>> = _seenApps.asStateFlow()

        private fun recordSeenApp(pkg: String, label: String) {
            if (seenAppsMap.put(pkg, label) != label) {
                _seenApps.value = seenAppsMap.entries
                    .map { it.key to it.value }
                    .sortedBy { it.second.lowercase() }
            }
        }

        fun isPermissionGranted(context: Context): Boolean {
            val enabled = Settings.Secure.getString(
                context.contentResolver,
                "enabled_notification_listeners",
            ) ?: return false
            val flat = ComponentName(context, PhoneNotificationListener::class.java).flattenToString()
            return enabled.split(':').any { it.equals(flat, ignoreCase = true) }
        }

        /**
         * Executes an inline reply received from Desktop via Android RemoteInput + PendingIntent.
         */
        fun executeInlineReply(context: Context, req: NotificationReplyRequest): NotificationReplyResponse {
            val pending = pendingReplies[req.replyId]
                ?: return NotificationReplyResponse.newBuilder()
                    .setReplyId(req.replyId)
                    .setSuccess(false)
                    .setErrorMessage("Thông báo đã hết hạn hoặc không còn hỗ trợ trả lời")
                    .build()

            return runCatching {
                val fillIn = Intent()
                val results = Bundle()
                if (pending.remoteInputs != null) {
                    for (ri in pending.remoteInputs) {
                        if (ri.allowFreeFormInput) {
                            results.putCharSequence(ri.resultKey, req.replyText)
                        }
                    }
                    RemoteInput.addResultsToIntent(pending.remoteInputs, fillIn, results)
                } else if (pending.compatRemoteInputs != null) {
                    for (ri in pending.compatRemoteInputs) {
                        if (ri.allowFreeFormInput) {
                            results.putCharSequence(ri.resultKey, req.replyText)
                        }
                    }
                    androidx.core.app.RemoteInput.addResultsToIntent(
                        pending.compatRemoteInputs,
                        fillIn,
                        results,
                    )
                }
                pending.actionIntent.send(context, 0, fillIn)
                NotificationReplyResponse.newBuilder()
                    .setReplyId(req.replyId)
                    .setSuccess(true)
                    .build()
            }.getOrElse { err ->
                Log.w(TAG, "Inline reply failed: ${err.message}")
                NotificationReplyResponse.newBuilder()
                    .setReplyId(req.replyId)
                    .setSuccess(false)
                    .setErrorMessage(err.message ?: "Không thể gửi trả lời")
                    .build()
            }
        }

        /**
         * Dismisses an Android notification (Phone -> PC -> Phone dismiss sync)
         * or cancels a PC->Android notification posted by Phone Connect.
         */
        fun dismissByKey(context: Context, key: String) {
            seenHashes.remove(key)
            pendingReplies.entries.removeIf { it.value.sbnKey == key }
            runCatching { activeService?.cancelNotification(key) }
            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            runCatching { nm?.cancel(key, PC_NOTIF_ID) }
        }

        /**
         * Displays a notification forwarded from Desktop (PC -> Android).
         */
        fun showPcNotification(context: Context, localDeviceId: String, event: NotificationEvent) {
            if (event.originDeviceId == localDeviceId) return

            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
            val channel = NotificationChannel(
                PC_NOTIF_CHANNEL_ID,
                "Thông báo từ máy tính",
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply {
                description = "Đồng bộ thông báo từ PC sang điện thoại"
            }
            nm.createNotificationChannel(channel)

            val deleteIntent = PendingIntent.getBroadcast(
                context,
                event.notificationKey.hashCode(),
                Intent(context, PcNotificationDismissReceiver::class.java).apply {
                    putExtra(PcNotificationDismissReceiver.EXTRA_KEY, event.notificationKey)
                },
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )

            val title = if (event.appName.isNotBlank()) {
                "${event.appName}: ${event.title}"
            } else {
                event.title
            }

            val notif = NotificationCompat.Builder(context, PC_NOTIF_CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle(title)
                .setContentText(event.text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(event.text))
                .setAutoCancel(true)
                .setDeleteIntent(deleteIntent)
                .build()

            nm.notify(event.notificationKey, PC_NOTIF_ID, notif)
        }
    }
}

class PcNotificationDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val key = intent.getStringExtra(EXTRA_KEY) ?: return
        (context.applicationContext as? PhoneConnectApp)?.controlClient?.sendNotificationDismiss(key)
    }

    companion object {
        const val EXTRA_KEY = "notification_key"
    }
}
