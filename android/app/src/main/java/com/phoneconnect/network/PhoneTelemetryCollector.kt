package com.phoneconnect.network

import android.app.ActivityManager
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.wifi.WifiManager
import android.os.BatteryManager
import com.phoneconnect.proto.v1.PhoneTelemetryUpdate

object PhoneTelemetryCollector {
    fun collect(context: Context): PhoneTelemetryUpdate {
        // Battery % & charging state
        val batteryIntent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = batteryIntent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = batteryIntent?.getIntExtra(BatteryManager.EXTRA_SCALE, 100) ?: 100
        val batteryPct = if (level >= 0 && scale > 0) (level * 100 / scale).coerceIn(0, 100) else 0
        val status = batteryIntent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val isCharging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
            status == BatteryManager.BATTERY_STATUS_FULL

        // Wi-Fi SSID & RSSI
        var ssid = ""
        var rssi = 0
        runCatching {
            val wifiMgr = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            @Suppress("DEPRECATION")
            val info = wifiMgr?.connectionInfo
            if (info != null) {
                rssi = info.rssi
                val rawSsid = info.ssid?.trim('"').orEmpty()
                if (rawSsid != "<unknown ssid>") {
                    ssid = rawSsid
                }
            }
        }

        // Device RAM (free / total bytes)
        val actMgr = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
        val memInfo = ActivityManager.MemoryInfo()
        actMgr?.getMemoryInfo(memInfo)

        return PhoneTelemetryUpdate.newBuilder()
            .setBatteryPercent(batteryPct)
            .setIsCharging(isCharging)
            .setWifiSsid(ssid)
            .setWifiRssiDbm(rssi)
            .setRamFreeBytes(memInfo.availMem)
            .setRamTotalBytes(memInfo.totalMem)
            .build()
    }
}
