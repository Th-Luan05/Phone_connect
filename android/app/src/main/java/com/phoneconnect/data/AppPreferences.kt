package com.phoneconnect.data

import android.content.Context
import android.os.Build
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.util.UUID

class AppPreferences(context: Context) {
    private val prefs = context.getSharedPreferences("phone_connect_prefs", Context.MODE_PRIVATE)
    private val json = Json { ignoreUnknownKeys = true }

    val deviceId: String
        get() = prefs.getString(KEY_DEVICE_ID, null) ?: UUID.randomUUID().toString().also {
            prefs.edit().putString(KEY_DEVICE_ID, it).apply()
        }

    var deviceName: String
        get() = prefs.getString(KEY_DEVICE_NAME, null) ?: "${Build.MANUFACTURER} ${Build.MODEL}".trim()
        set(value) = prefs.edit().putString(KEY_DEVICE_NAME, value).apply()

    var activePcId: String?
        get() = prefs.getString(KEY_ACTIVE_PC_ID, null)
        set(value) = prefs.edit().putString(KEY_ACTIVE_PC_ID, value).apply()

    var touchpadSensitivity: Float
        get() = prefs.getFloat(KEY_TOUCHPAD_SENSITIVITY, 1.5f)
        set(value) = prefs.edit().putFloat(KEY_TOUCHPAD_SENSITIVITY, value.coerceIn(0.4f, 4.0f)).apply()

    var volumeKeysForSlides: Boolean
        get() = prefs.getBoolean(KEY_VOLUME_SLIDES, true)
        set(value) = prefs.edit().putBoolean(KEY_VOLUME_SLIDES, value).apply()

    var storageSharingEnabled: Boolean
        get() = prefs.getBoolean(KEY_STORAGE_SHARING_ENABLED, true)
        set(value) = prefs.edit().putBoolean(KEY_STORAGE_SHARING_ENABLED, value).apply()

    var storageReadOnly: Boolean
        get() = prefs.getBoolean(KEY_STORAGE_READ_ONLY, false)
        set(value) = prefs.edit().putBoolean(KEY_STORAGE_READ_ONLY, value).apply()

    fun getPairedPcs(): List<PairedPc> {
        val raw = prefs.getString(KEY_PAIRED_PCS, null) ?: return emptyList()
        return runCatching { json.decodeFromString<List<PairedPc>>(raw) }.getOrDefault(emptyList())
    }

    fun upsertPairedPc(pc: PairedPc): List<PairedPc> {
        val list = getPairedPcs().filterNot {
            it.deviceId == pc.deviceId || it.certFingerprintSha256.equals(pc.certFingerprintSha256, ignoreCase = true)
        } + pc
        savePairedPcs(list)
        activePcId = pc.deviceId
        return list
    }

    fun removePairedPc(deviceId: String): List<PairedPc> {
        val list = getPairedPcs().filterNot { it.deviceId == deviceId }
        savePairedPcs(list)
        if (activePcId == deviceId) {
            activePcId = list.firstOrNull()?.deviceId
        }
        return list
    }

    fun getBlockedNotificationPackages(): Set<String> =
        prefs.getStringSet(KEY_BLOCKED_NOTIF_PKGS, emptySet())?.toSet() ?: emptySet()

    fun setNotificationPackageBlocked(pkg: String, blocked: Boolean): Set<String> {
        val updated = getBlockedNotificationPackages().toMutableSet()
        if (blocked) updated.add(pkg) else updated.remove(pkg)
        prefs.edit().putStringSet(KEY_BLOCKED_NOTIF_PKGS, updated).apply()
        return updated
    }

    private fun savePairedPcs(list: List<PairedPc>) {
        prefs.edit().putString(KEY_PAIRED_PCS, json.encodeToString(list)).apply()
    }

    companion object {
        private const val KEY_DEVICE_ID = "device_id"
        private const val KEY_DEVICE_NAME = "device_name"
        private const val KEY_PAIRED_PCS = "paired_pcs"
        private const val KEY_ACTIVE_PC_ID = "active_pc_id"
        private const val KEY_TOUCHPAD_SENSITIVITY = "touchpad_sensitivity"
        private const val KEY_VOLUME_SLIDES = "volume_slides"
        private const val KEY_BLOCKED_NOTIF_PKGS = "blocked_notif_pkgs"
        private const val KEY_STORAGE_SHARING_ENABLED = "storage_sharing_enabled"
        private const val KEY_STORAGE_READ_ONLY = "storage_read_only"
    }
}
