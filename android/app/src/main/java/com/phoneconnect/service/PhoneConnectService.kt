package com.phoneconnect.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import com.phoneconnect.MainActivity
import com.phoneconnect.PhoneConnectApp
import com.phoneconnect.data.ConnectionStatus
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

class PhoneConnectService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var batteryReceiver: BroadcastReceiver? = null
    private var lowBatteryAlertSent = false
    private var fullBatteryAlertSent = false

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()

        val app = application as PhoneConnectApp
        val initialNotification = buildNotification("Đang khởi động kết nối…")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                initialNotification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE or
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } else {
            startForeground(NOTIFICATION_ID, initialNotification)
        }

        // Observe connection state to keep notification updated
        serviceScope.launch {
            app.controlClient.connectionState.collect { st ->
                val text = when (st.status) {
                    ConnectionStatus.CONNECTED -> "Đã kết nối: ${st.activePc?.deviceName ?: "PC"}"
                    ConnectionStatus.CONNECTING -> st.statusMessage
                    ConnectionStatus.ERROR -> st.statusMessage
                    ConnectionStatus.DISCONNECTED -> st.statusMessage
                }
                val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                nm.notify(NOTIFICATION_ID, buildNotification(text))
            }
        }

        registerNetworkReconnectCallback(app)
        registerPassiveBatteryThresholdReceiver(app)
        app.lanDiscovery.startSignalListener { signal ->
            app.controlClient.handlePcConnectSignal(signal)
        }
        app.controlClient.probeOnceAndConnect()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as PhoneConnectApp
        when (intent?.action) {
            ACTION_DISCONNECT -> {
                app.controlClient.disconnect()
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_RECONNECT -> {
                app.controlClient.probeOnceAndConnect()
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        unregisterNetworkCallback()
        batteryReceiver?.let { runCatching { unregisterReceiver(it) } }
        batteryReceiver = null
        val app = application as PhoneConnectApp
        app.lanDiscovery.stopSignalListener()
        app.lanDiscovery.stop()
        serviceScope.cancel()
        super.onDestroy()
    }

    /**
     * Passive OS broadcast listener (0% polling): when Desktop is hidden in System Tray
     * (periodic telemetry paused), sends a single packet ONLY if phone battery crosses
     * <= 20% (discharging) or 100% (charging) so Desktop still shows low/full battery alerts.
     */
    private fun registerPassiveBatteryThresholdReceiver(app: PhoneConnectApp) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (app.controlClient.connectionState.value.status != ConnectionStatus.CONNECTED) return
                if (app.controlClient.desktopWantsPhoneTelemetry.value) return

                val level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
                val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, 100)
                if (level < 0 || scale <= 0) return
                val pct = (level * 100 / scale).coerceIn(0, 100)
                val status = intent.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
                val charging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
                    status == BatteryManager.BATTERY_STATUS_FULL

                if (charging || pct >= 25) lowBatteryAlertSent = false
                if (!charging || pct <= 95) fullBatteryAlertSent = false

                if (!charging && pct <= 20 && !lowBatteryAlertSent) {
                    lowBatteryAlertSent = true
                    app.controlClient.sendPhoneTelemetryNow()
                } else if (charging && pct >= 100 && !fullBatteryAlertSent) {
                    fullBatteryAlertSent = true
                    app.controlClient.sendPhoneTelemetryNow()
                }
            }
        }
        batteryReceiver = receiver
        runCatching { registerReceiver(receiver, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun registerNetworkReconnectCallback(app: PhoneConnectApp) {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val req = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .build()

        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                // Auto-reconnect (starting fast 3-phase multi-PC scan) when Wi-Fi connects or switches AP
                if (app.controlClient.connectionState.value.status != ConnectionStatus.CONNECTED) {
                    app.controlClient.nudgeReconnect()
                }
            }
        }
        networkCallback = cb
        runCatching { cm.registerNetworkCallback(req, cb) }
    }

    private fun unregisterNetworkCallback() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        networkCallback?.let { runCatching { cm.unregisterNetworkCallback(it) } }
        networkCallback = null
    }

    private fun createNotificationChannel() {
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Phone Connect Service",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Duy trì kết nối TLS với máy tính và gửi nhanh Clipboard"
            setShowBadge(false)
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(statusText: String): Notification {
        val openAppIntent = PendingIntent.getActivity(
            this,
            1,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val sendClipIntent = PendingIntent.getActivity(
            this,
            2,
            Intent(this, ClipboardActionActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_HISTORY
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val sendFileIntent = PendingIntent.getActivity(
            this,
            3,
            Intent(this, MainActivity::class.java).apply {
                action = MainActivity.ACTION_OPEN_FILE_PICKER
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                    Intent.FLAG_ACTIVITY_SINGLE_TOP or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setContentTitle("Phone Connect")
            .setContentText(statusText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openAppIntent)
            .addAction(0, "Gửi Clipboard", sendClipIntent)
            .addAction(0, "Gửi file", sendFileIntent)
            .build()
    }

    companion object {
        private const val CHANNEL_ID = "phone_connect_foreground"
        private const val NOTIFICATION_ID = 1001
        const val ACTION_RECONNECT = "com.phoneconnect.ACTION_RECONNECT"
        const val ACTION_DISCONNECT = "com.phoneconnect.ACTION_DISCONNECT"

        fun start(context: Context) {
            val intent = Intent(context, PhoneConnectService::class.java)
            context.startForegroundService(intent)
        }
    }
}
