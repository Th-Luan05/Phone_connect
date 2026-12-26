package com.phoneconnect.service

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log
import androidx.core.app.NotificationCompat
import com.phoneconnect.PhoneConnectApp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlin.math.PI
import kotlin.math.sin

object FindPhoneController {
    private const val TAG = "FindPhoneController"
    private const val ALERT_CHANNEL_ID = "phone_connect_find_phone"
    private const val ALERT_NOTIFICATION_ID = 2002
    private const val SAMPLE_RATE = 44_100

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val _isRinging = MutableStateFlow(false)
    val isRinging: StateFlow<Boolean> = _isRinging.asStateFlow()

    private var alarmAudioJob: Job? = null
    private var flashJob: Job? = null
    private var savedAlarmVolume: Int? = null
    private var audioFocusRequest: AudioFocusRequest? = null

    fun startRinging(context: Context, enableFlash: Boolean) {
        val appCtx = context.applicationContext
        if (_isRinging.value) return
        _isRinging.value = true

        val alarmAttrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_ALARM)
            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
            .build()

        // 1. Request alarm audio focus, save current alarm volume, and raise to max
        //    (USAGE_ALARM bypasses Silent / Vibrate modes on Android).
        val audioMgr = appCtx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        if (audioMgr != null) {
            val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                .setAudioAttributes(alarmAttrs)
                .build()
            audioFocusRequest = req
            runCatching { audioMgr.requestAudioFocus(req) }

            savedAlarmVolume = audioMgr.getStreamVolume(AudioManager.STREAM_ALARM)
            val maxVol = audioMgr.getStreamMaxVolume(AudioManager.STREAM_ALARM)
            runCatching {
                audioMgr.setStreamVolume(AudioManager.STREAM_ALARM, maxVol, 0)
            }
        }

        // 2. Play synthesized loud looping sonar alarm via AudioTrack (USAGE_ALARM)
        //    Guaranteed to ring loudly on every Android 12+ device regardless of system ringtone URI.
        startAlarmAudioTrack(alarmAttrs)

        // 3. Continuous vibration pattern
        val vibrator = getVibrator(appCtx)
        vibrator?.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 700, 400), 0))

        // 4. Optional flashlight strobe
        if (enableFlash) {
            startTorchStrobe(appCtx)
        }

        // 5. Notify Desktop & show full-screen waking activity/notification
        (appCtx as? PhoneConnectApp)?.controlClient?.sendFindPhoneStatus(true)
        showFullScreenAlert(appCtx)
    }

    fun stopRinging(context: Context) {
        val appCtx = context.applicationContext
        if (!_isRinging.value) return
        _isRinging.value = false

        alarmAudioJob?.cancel()
        alarmAudioJob = null

        flashJob?.cancel()
        flashJob = null
        setTorch(appCtx, false)

        getVibrator(appCtx)?.cancel()

        // Restore previous alarm volume & abandon audio focus
        val audioMgr = appCtx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        val prevVol = savedAlarmVolume
        savedAlarmVolume = null
        if (audioMgr != null) {
            if (prevVol != null) {
                runCatching {
                    audioMgr.setStreamVolume(AudioManager.STREAM_ALARM, prevVol, 0)
                }
            }
            audioFocusRequest?.let { req ->
                runCatching { audioMgr.abandonAudioFocusRequest(req) }
            }
            audioFocusRequest = null
        }

        val nm = appCtx.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
        nm?.cancel(ALERT_NOTIFICATION_ID)

        (appCtx as? PhoneConnectApp)?.controlClient?.sendFindPhoneStatus(false)
    }

    private fun startAlarmAudioTrack(alarmAttrs: AudioAttributes) {
        alarmAudioJob?.cancel()
        alarmAudioJob = scope.launch(Dispatchers.IO) {
            val patternPcm = buildFindMyPhonePatternPcm()
            val minBuf = AudioTrack.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
            ).coerceAtLeast(4096)

            var track: AudioTrack? = null
            try {
                track = AudioTrack.Builder()
                    .setAudioAttributes(alarmAttrs)
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(SAMPLE_RATE)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build()
                    )
                    .setBufferSizeInBytes(maxOf(minBuf, patternPcm.size * 2))
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()

                track.setVolume(AudioTrack.getMaxVolume())
                track.play()

                while (isActive && _isRinging.value) {
                    val written = track.write(patternPcm, 0, patternPcm.size, AudioTrack.WRITE_BLOCKING)
                    if (written < 0) {
                        Log.w(TAG, "AudioTrack write error: $written")
                        break
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Alarm AudioTrack failed", e)
            } finally {
                runCatching {
                    track?.pause()
                    track?.flush()
                    track?.stop()
                    track?.release()
                }
            }
        }
    }

    /**
     * Synthesizes a 1.2-second Find-My-Phone chime cycle:
     * 3 crisp ascending sonar tones (880Hz, 1175Hz, 1760Hz) with smooth envelopes + brief pause.
     */
    private fun buildFindMyPhonePatternPcm(): ShortArray {
        val totalSamples = (SAMPLE_RATE * 1.2).toInt()
        val pcm = ShortArray(totalSamples)

        fun writeTone(startSec: Double, durSec: Double, freqHz: Double) {
            val startIdx = (startSec * SAMPLE_RATE).toInt()
            val count = (durSec * SAMPLE_RATE).toInt()
            val fadeSamples = (0.015 * SAMPLE_RATE).toInt().coerceAtLeast(1)
            for (i in 0 until count) {
                val idx = startIdx + i
                if (idx >= pcm.size) break
                val env = when {
                    i < fadeSamples -> i.toDouble() / fadeSamples
                    i > count - fadeSamples -> (count - i).toDouble() / fadeSamples
                    else -> 1.0
                }
                val t = i.toDouble() / SAMPLE_RATE
                val sample = (sin(2.0 * PI * freqHz * t) * 0.78 + sin(2.0 * PI * freqHz * 2.0 * t) * 0.18) * env
                pcm[idx] = (sample * Short.MAX_VALUE * 0.95).toInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            }
        }

        writeTone(0.00, 0.18, 880.0)   // A5
        writeTone(0.22, 0.18, 1174.66) // D6
        writeTone(0.44, 0.30, 1760.0)  // A6
        return pcm
    }

    private fun showFullScreenAlert(context: Context) {
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            ALERT_CHANNEL_ID,
            "Tìm điện thoại",
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = "Báo chuông khi tìm điện thoại từ máy tính"
            setSound(null, null)
        }
        nm.createNotificationChannel(channel)

        val fullScreenIntent = Intent(context, FindPhoneActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val pi = PendingIntent.getActivity(
            context,
            20,
            fullScreenIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val notif = NotificationCompat.Builder(context, ALERT_CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_lock_idle_alarm)
            .setContentTitle("Đang tìm điện thoại!")
            .setContentText("Chạm để dừng chuông")
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setCategory(NotificationCompat.CATEGORY_ALARM)
            .setOngoing(true)
            .setFullScreenIntent(pi, true)
            .setContentIntent(pi)
            .build()

        nm.notify(ALERT_NOTIFICATION_ID, notif)
        runCatching { context.startActivity(fullScreenIntent) }
    }

    private fun startTorchStrobe(context: Context) {
        flashJob?.cancel()
        flashJob = scope.launch(Dispatchers.IO) {
            var on = true
            try {
                while (isActive && _isRinging.value) {
                    setTorch(context, on)
                    on = !on
                    delay(400)
                }
            } finally {
                setTorch(context, false)
            }
        }
    }

    private fun setTorch(context: Context, enabled: Boolean) {
        runCatching {
            val camMgr = context.getSystemService(Context.CAMERA_SERVICE) as? CameraManager ?: return
            val camId = camMgr.cameraIdList.firstOrNull { id ->
                val chars = camMgr.getCameraCharacteristics(id)
                chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true &&
                    chars.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
            } ?: return
            camMgr.setTorchMode(camId, enabled)
        }
    }

    private fun getVibrator(context: Context): Vibrator? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            (context.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }
    }
}
