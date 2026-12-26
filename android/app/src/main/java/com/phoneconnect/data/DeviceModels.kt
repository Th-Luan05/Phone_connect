package com.phoneconnect.data

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class QrPairingPayload(
    val version: Int = 1,
    @SerialName("device_id") val deviceId: String,
    @SerialName("device_name") val deviceName: String,
    val ips: List<String> = emptyList(),
    val port: Int = 45679,
    @SerialName("cert_fingerprint_sha256") val certFingerprintSha256: String,
    @SerialName("pairing_token") val pairingToken: String,
    @SerialName("expires_at_ms") val expiresAtMs: Long = 0L,
)

@Serializable
data class PairedPc(
    val deviceId: String,
    val deviceName: String,
    val host: String,
    val controlPort: Int,
    val dataPort: Int = 45680,
    val certFingerprintSha256: String,
    val pairedAtMs: Long = System.currentTimeMillis(),
)

data class DiscoveredPc(
    val deviceId: String,
    val deviceName: String,
    val platform: String,
    val host: String,
    val controlPort: Int,
    val dataPort: Int,
    val certFingerprintSha256: String,
)

enum class ConnectionStatus {
    DISCONNECTED,
    CONNECTING,
    CONNECTED,
    ERROR,
}

data class ConnectionUiState(
    val status: ConnectionStatus = ConnectionStatus.DISCONNECTED,
    val activePc: PairedPc? = null,
    val statusMessage: String = "Chưa kết nối",
)

data class ClipboardUiState(
    val lastText: String = "",
    val isUrl: Boolean = false,
    val fromPc: Boolean = false,
    val updatedAtMs: Long = 0L,
)

data class FileTransferUiState(
    val activeTransferId: String? = null,
    val currentFileName: String = "",
    val completedFiles: Int = 0,
    val totalFiles: Int = 0,
    val bytesSent: Long = 0L,
    val totalBytes: Long = 0L,
    val inProgress: Boolean = false,
    val statusText: String = "",
)

data class CommandOutputUi(
    val executed: Boolean = false,
    val exitCode: Int = 0,
    val stdout: String = "",
    val stderr: String = "",
    val errorMessage: String = "",
)
