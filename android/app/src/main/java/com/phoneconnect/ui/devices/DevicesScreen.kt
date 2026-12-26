package com.phoneconnect.ui.devices

import android.content.Intent
import android.net.Uri
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.OpenInBrowser
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.UploadFile
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.phoneconnect.data.ClipboardUiState
import com.phoneconnect.data.CommandOutputUi
import com.phoneconnect.data.ConnectionStatus
import com.phoneconnect.data.ConnectionUiState
import com.phoneconnect.data.FileTransferUiState
import com.phoneconnect.data.PairedPc
import com.phoneconnect.proto.v1.PcTelemetryUpdate
import com.phoneconnect.proto.v1.PresetCommand

@Composable
fun DevicesScreen(
    padding: PaddingValues,
    connectionState: ConnectionUiState,
    pcTelemetry: PcTelemetryUpdate?,
    pairedPcs: List<PairedPc>,
    pairingMessage: String?,
    clipboardState: ClipboardUiState,
    fileTransferState: FileTransferUiState,
    presets: List<PresetCommand>,
    oneshotEnabled: Boolean,
    lastCommandOutput: CommandOutputUi?,
    onScanQrClick: () -> Unit,
    onRefreshDiscovery: () -> Unit,
    onSelectPairedPc: (PairedPc) -> Unit,
    onUnpairPc: (String) -> Unit,
    onSendCurrentClipboard: () -> Unit,
    onSendManualClipboard: (String) -> Unit,
    onPickFiles: () -> Unit,
    onPickFolder: () -> Unit,
    onCancelTransfer: () -> Unit,
    onRefreshPresets: () -> Unit,
    onRunPreset: (String) -> Unit,
    onRunOneshot: (String) -> Unit,
    onPcCardExpandedChanged: (Boolean) -> Unit = {},
    onCommandsExpanded: () -> Unit = {},
    initialExpandedKey: String? = null,
    onExpandedKeyConsumed: () -> Unit = {},
) {
    val context = LocalContext.current
    // Exclusive accordion state: only one card expanded at a time, all collapsed by default.
    var expandedKey by remember { mutableStateOf<String?>(null) }
    var manualClipText by remember { mutableStateOf("") }
    var oneshotText by remember { mutableStateOf("") }
    var confirmPreset by remember { mutableStateOf<PresetCommand?>(null) }

    if (initialExpandedKey != null && expandedKey != initialExpandedKey) {
        expandedKey = initialExpandedKey
        onExpandedKeyConsumed()
    }

    fun toggleKey(key: String) {
        val next = if (expandedKey == key) null else key
        expandedKey = next
        val activePcId = connectionState.activePc?.deviceId
        onPcCardExpandedChanged(activePcId != null && next == "pc:$activePcId")
        if (next == "commands") {
            onCommandsExpanded()
        }
    }

    if (confirmPreset != null) {
        val target = confirmPreset!!
        AlertDialog(
            onDismissRequest = { confirmPreset = null },
            title = { Text("Xác nhận chạy lệnh") },
            text = { Text("Bạn có chắc muốn chạy \"${target.name}\" trên PC?") },
            confirmButton = {
                TextButton(onClick = {
                    onRunPreset(target.commandId)
                    confirmPreset = null
                }) {
                    Text("Chạy")
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmPreset = null }) {
                    Text("Hủy")
                }
            },
        )
    }

    val isConnected = connectionState.status == ConnectionStatus.CONNECTED

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(padding)
            .padding(horizontal = 16.dp),
        contentPadding = PaddingValues(vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // Show compact pairing / status card ONLY when NOT connected.
        if (!isConnected) {
            item(key = "connect_banner") {
                val containerColor = when (connectionState.status) {
                    ConnectionStatus.ERROR -> MaterialTheme.colorScheme.errorContainer
                    else -> MaterialTheme.colorScheme.surfaceVariant
                }
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    colors = CardDefaults.cardColors(containerColor = containerColor),
                ) {
                    Column(modifier = Modifier.padding(16.dp)) {
                        Text("Chưa kết nối máy tính", style = MaterialTheme.typography.titleMedium)
                        Spacer(Modifier.height(4.dp))
                        Text(connectionState.statusMessage, style = MaterialTheme.typography.bodySmall)
                        if (!pairingMessage.isNullOrBlank()) {
                            Spacer(Modifier.height(6.dp))
                            Text(pairingMessage, style = MaterialTheme.typography.bodySmall)
                        }
                        Spacer(Modifier.height(12.dp))
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(onClick = onScanQrClick) {
                                Icon(Icons.Default.QrCodeScanner, contentDescription = null)
                                Spacer(Modifier.padding(4.dp))
                                Text("Quét mã QR")
                            }
                            OutlinedButton(onClick = onRefreshDiscovery) {
                                Icon(Icons.Default.Refresh, contentDescription = null)
                                Spacer(Modifier.padding(4.dp))
                                Text("Quét LAN")
                            }
                        }
                    }
                }
            }
        }

        // Paired PCs — collapsed shows ONLY the PC name; expanded shows IP:port, live PC telemetry, and actions.
        if (pairedPcs.isNotEmpty()) {
            item(key = "header_pcs") {
                Text(
                    "Máy tính đã ghép đôi",
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.primary,
                )
            }

            items(pairedPcs, key = { "pc:${it.deviceId}" }) { pc ->
                val itemKey = "pc:${pc.deviceId}"
                val isExpanded = expandedKey == itemKey
                val isActive = connectionState.activePc?.deviceId == pc.deviceId
                val isPcConnected = isActive && isConnected

                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.fillMaxWidth()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { toggleKey(itemKey) }
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                                modifier = Modifier.weight(1f),
                            ) {
                                Icon(Icons.Default.Computer, contentDescription = null)
                                Text(
                                    text = pc.deviceName,
                                    style = MaterialTheme.typography.titleMedium,
                                )
                                if (isPcConnected) {
                                    Box(
                                        modifier = Modifier
                                            .size(8.dp)
                                            .clip(CircleShape)
                                            .background(Color(0xFF22C55E))
                                    )
                                }
                            }
                            Icon(
                                imageVector = if (isExpanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                                contentDescription = if (isExpanded) "Thu gọn" else "Mở rộng",
                            )
                        }

                        AnimatedVisibility(
                            visible = isExpanded,
                            enter = expandVertically(),
                            exit = shrinkVertically(),
                        ) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(start = 16.dp, end = 16.dp, bottom = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                HorizontalDivider()
                                Text(
                                    "${pc.host}:${pc.controlPort}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )

                                if (isPcConnected && pcTelemetry != null) {
                                    val ramUsedGb = pcTelemetry.ramUsedBytes / (1024.0 * 1024.0 * 1024.0)
                                    val ramTotalGb = pcTelemetry.ramTotalBytes / (1024.0 * 1024.0 * 1024.0)
                                    Text(
                                        "CPU: ${"%.1f".format(pcTelemetry.cpuUsagePercent)}% · RAM: ${"%.1f".format(ramUsedGb)} / ${"%.1f".format(ramTotalGb)} GB",
                                        style = MaterialTheme.typography.bodyMedium,
                                    )
                                    val extraParts = buildList {
                                        if (pcTelemetry.hasTemperatureCelsius()) {
                                            add("Nhiệt độ: ${"%.0f".format(pcTelemetry.temperatureCelsius)}°C")
                                        }
                                        if (pcTelemetry.hasBatteryPercent()) {
                                            val st = if (pcTelemetry.isCharging) "đang sạc" else "dùng pin"
                                            add("Pin laptop: ${pcTelemetry.batteryPercent}% ($st)")
                                        }
                                    }
                                    if (extraParts.isNotEmpty()) {
                                        Text(
                                            extraParts.joinToString(" · "),
                                            style = MaterialTheme.typography.bodySmall,
                                        )
                                    }
                                    Text(
                                        "Mạng: ↓ ${formatSpeed(pcTelemetry.netRxBytesPerSec)} · ↑ ${formatSpeed(pcTelemetry.netTxBytesPerSec)}",
                                        style = MaterialTheme.typography.bodySmall,
                                    )
                                } else if (isPcConnected) {
                                    Text(
                                        "Đang chờ thông số từ máy tính…",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }

                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    if (!isPcConnected) {
                                        Button(
                                            onClick = { onSelectPairedPc(pc) },
                                            modifier = Modifier.weight(1f),
                                        ) {
                                            Text(if (isActive) "Kết nối lại" else "Chọn kết nối")
                                        }
                                    } else {
                                        Spacer(Modifier.weight(1f))
                                    }
                                    OutlinedButton(onClick = { onUnpairPc(pc.deviceId) }) {
                                        Icon(Icons.Default.Delete, contentDescription = null)
                                        Spacer(Modifier.padding(2.dp))
                                        Text("Hủy ghép đôi")
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Quick-access collapsible feature cards
        item(key = "header_actions") {
            Spacer(Modifier.height(2.dp))
            Text(
                "Tác vụ nhanh",
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.primary,
            )
        }

        // 1. Chia sẻ Clipboard (Accordion)
        item(key = "card_clipboard") {
            AccordionCard(
                title = "Chia sẻ Clipboard",
                icon = Icons.Default.ContentPaste,
                expanded = expandedKey == "clipboard",
                onToggle = { toggleKey("clipboard") },
            ) {
                if (clipboardState.lastText.isNotEmpty()) {
                    Text(
                        text = (if (clipboardState.fromPc) "Từ PC: " else "Đã gửi: ") + clipboardState.lastText,
                        style = MaterialTheme.typography.bodySmall,
                        maxLines = 4,
                    )
                    if (clipboardState.isUrl) {
                        OutlinedButton(onClick = {
                            runCatching {
                                context.startActivity(
                                    Intent(Intent.ACTION_VIEW, Uri.parse(clipboardState.lastText.trim()))
                                )
                            }
                        }) {
                            Icon(Icons.Default.OpenInBrowser, contentDescription = null)
                            Spacer(Modifier.padding(4.dp))
                            Text("Mở link trong trình duyệt")
                        }
                    }
                }
                Button(onClick = onSendCurrentClipboard) {
                    Icon(Icons.Default.ContentPaste, contentDescription = null)
                    Spacer(Modifier.padding(4.dp))
                    Text("Gửi Clipboard hiện tại sang PC")
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OutlinedTextField(
                        value = manualClipText,
                        onValueChange = { manualClipText = it },
                        label = { Text("Hoặc nhập văn bản gửi nhanh") },
                        modifier = Modifier.weight(1f),
                        singleLine = true,
                    )
                    OutlinedButton(
                        onClick = {
                            if (manualClipText.isNotBlank()) {
                                onSendManualClipboard(manualClipText)
                                manualClipText = ""
                            }
                        }
                    ) {
                        Text("Gửi")
                    }
                }
            }
        }

        // 2. Truyền tệp & Thư mục (Accordion)
        item(key = "card_files") {
            val subtitleBadge = if (fileTransferState.inProgress && fileTransferState.totalBytes > 0) {
                val pct = ((fileTransferState.bytesSent.toFloat() / fileTransferState.totalBytes.toFloat()) * 100)
                    .toInt()
                    .coerceIn(0, 100)
                "$pct%"
            } else null

            AccordionCard(
                title = "Truyền tệp & Thư mục",
                icon = Icons.Default.FolderOpen,
                badge = subtitleBadge,
                expanded = expandedKey == "files",
                onToggle = { toggleKey("files") },
            ) {
                Text(
                    "Gửi nhiều file hoặc cả thư mục (giữ cấu trúc, SHA-256, hỗ trợ Resume). Có thể dùng trực tiếp Android Share Sheet.",
                    style = MaterialTheme.typography.bodySmall,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = onPickFiles, enabled = !fileTransferState.inProgress) {
                        Icon(Icons.Default.UploadFile, contentDescription = null)
                        Spacer(Modifier.padding(4.dp))
                        Text("Chọn nhiều file")
                    }
                    OutlinedButton(onClick = onPickFolder, enabled = !fileTransferState.inProgress) {
                        Icon(Icons.Default.FolderOpen, contentDescription = null)
                        Spacer(Modifier.padding(4.dp))
                        Text("Chọn thư mục")
                    }
                }
                if (fileTransferState.inProgress) {
                    val progress = if (fileTransferState.totalBytes > 0) {
                        (fileTransferState.bytesSent.toFloat() / fileTransferState.totalBytes.toFloat())
                            .coerceIn(0f, 1f)
                    } else 0f
                    LinearProgressIndicator(
                        progress = { progress },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            "${fileTransferState.statusText} (${(progress * 100).toInt()}%)",
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = onCancelTransfer) {
                            Text("Hủy")
                        }
                    }
                } else if (fileTransferState.statusText.isNotEmpty()) {
                    Text(fileTransferState.statusText, style = MaterialTheme.typography.bodySmall)
                }
            }
        }

        // 3. Chạy lệnh hệ thống (Accordion)
        item(key = "card_commands") {
            AccordionCard(
                title = "Chạy lệnh hệ thống",
                icon = Icons.Default.Terminal,
                expanded = expandedKey == "commands",
                onToggle = { toggleKey("commands") },
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text("Lệnh định sẵn trên PC", style = MaterialTheme.typography.labelLarge)
                    IconButton(onClick = onRefreshPresets) {
                        Icon(Icons.Default.Refresh, contentDescription = "Tải lại")
                    }
                }

                if (presets.isEmpty()) {
                    Text("Chưa nhận danh sách lệnh định sẵn từ PC.", style = MaterialTheme.typography.bodySmall)
                } else {
                    presets.forEach { preset ->
                        OutlinedButton(
                            modifier = Modifier.fillMaxWidth(),
                            onClick = {
                                if (preset.requireConfirm) {
                                    confirmPreset = preset
                                } else {
                                    onRunPreset(preset.commandId)
                                }
                            },
                        ) {
                            Icon(Icons.Default.PlayArrow, contentDescription = null)
                            Spacer(Modifier.padding(4.dp))
                            Text(preset.name)
                        }
                    }
                }

                if (oneshotEnabled) {
                    Spacer(Modifier.height(4.dp))
                    Text("Chế độ One-shot (đã bật trên PC)", style = MaterialTheme.typography.labelLarge)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedTextField(
                            value = oneshotText,
                            onValueChange = { oneshotText = it },
                            label = { Text("Lệnh bash / PowerShell") },
                            modifier = Modifier.weight(1f),
                            singleLine = true,
                        )
                        Button(onClick = {
                            if (oneshotText.isNotBlank()) {
                                onRunOneshot(oneshotText.trim())
                            }
                        }) {
                            Text("Chạy")
                        }
                    }
                } else {
                    Text(
                        "Chạy lệnh tự do (One-shot) đang TẮT trên PC để bảo mật.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }

                if (lastCommandOutput != null) {
                    val outText = buildString {
                        appendLine("Exit code: ${lastCommandOutput.exitCode}")
                        if (lastCommandOutput.errorMessage.isNotBlank()) {
                            appendLine("Error: ${lastCommandOutput.errorMessage}")
                        }
                        if (lastCommandOutput.stdout.isNotBlank()) {
                            appendLine(lastCommandOutput.stdout.trim())
                        }
                        if (lastCommandOutput.stderr.isNotBlank()) {
                            appendLine("STDERR: ${lastCommandOutput.stderr.trim()}")
                        }
                    }.trim()
                    Text(
                        outText,
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                    )
                }
            }
        }
    }
}

@Composable
private fun AccordionCard(
    title: String,
    icon: ImageVector,
    expanded: Boolean,
    onToggle: () -> Unit,
    badge: String? = null,
    content: @Composable () -> Unit,
) {
    Card(modifier = Modifier.fillMaxWidth()) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable(onClick = onToggle)
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(icon, contentDescription = null)
                    Text(title, style = MaterialTheme.typography.titleMedium)
                    if (!badge.isNullOrEmpty()) {
                        Text(
                            badge,
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
                Icon(
                    imageVector = if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                    contentDescription = if (expanded) "Thu gọn" else "Mở rộng",
                )
            }

            AnimatedVisibility(
                visible = expanded,
                enter = expandVertically(),
                exit = shrinkVertically(),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    HorizontalDivider()
                    content()
                }
            }
        }
    }
}

private fun formatSpeed(bytesPerSec: Long): String {
    return when {
        bytesPerSec >= 1024 * 1024 -> "${"%.1f".format(bytesPerSec / (1024.0 * 1024.0))} MB/s"
        bytesPerSec >= 1024 -> "${"%.0f".format(bytesPerSec / 1024.0)} KB/s"
        else -> "$bytesPerSec B/s"
    }
}
