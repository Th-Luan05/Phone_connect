package com.phoneconnect.ui.tools

import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.phoneconnect.PhoneConnectApp
import com.phoneconnect.data.ConnectionStatus
import com.phoneconnect.data.ConnectionUiState
import com.phoneconnect.data.DiscoveredPc
import com.phoneconnect.service.PhoneNotificationListener

@Composable
fun ToolsScreen(
    padding: PaddingValues,
    connectionState: ConnectionUiState,
    discoveredPcs: List<DiscoveredPc>,
    pairingMessage: String?,
    onScanQrClick: () -> Unit,
    onRefreshDiscovery: () -> Unit,
    onPairPinPc: (DiscoveredPc) -> Unit,
) {
    val context = LocalContext.current
    val app = context.applicationContext as PhoneConnectApp
    val lifecycleOwner = LocalLifecycleOwner.current

    var notifGranted by remember {
        mutableStateOf(PhoneNotificationListener.isPermissionGranted(context))
    }
    val seenApps by PhoneNotificationListener.seenApps.collectAsState()
    var blockedPkgs by remember { mutableStateOf(app.prefs.getBlockedNotificationPackages()) }

    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                notifGranted = PhoneNotificationListener.isPermissionGranted(context)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(padding)
            .padding(horizontal = 16.dp),
        contentPadding = PaddingValues(vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        // 1. Quét & ghép nối thiết bị
        item(key = "section_pairing") {
            val containerColor = when (connectionState.status) {
                ConnectionStatus.CONNECTED -> MaterialTheme.colorScheme.primaryContainer
                ConnectionStatus.ERROR -> MaterialTheme.colorScheme.errorContainer
                else -> MaterialTheme.colorScheme.surfaceVariant
            }
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = containerColor),
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text("Quét & ghép nối thiết bị", style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.height(4.dp))
                    Text(connectionState.statusMessage, style = MaterialTheme.typography.bodyMedium)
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

        item(key = "header_discovered") {
            Text(
                "Máy tính tìm thấy trong LAN (${discoveredPcs.size})",
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.primary,
            )
        }

        if (discoveredPcs.isEmpty()) {
            item(key = "empty_discovered") {
                Text(
                    "Đang lắng nghe mDNS & UDP Broadcast trong mạng Wi-Fi…",
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        } else {
            items(discoveredPcs, key = { "disc:${it.deviceId}" }) { pc ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(pc.deviceName, style = MaterialTheme.typography.titleSmall)
                            Text(
                                "${pc.host}:${pc.controlPort} · ${pc.platform}",
                                style = MaterialTheme.typography.bodySmall,
                            )
                        }
                        OutlinedButton(onClick = { onPairPinPc(pc) }) {
                            Text("Ghép PIN")
                        }
                    }
                }
            }
        }

        // 2. Cài đặt thông báo & Bộ lọc ứng dụng
        item(key = "section_notifications") {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text("Cài đặt thông báo", style = MaterialTheme.typography.titleMedium)
                    Text(
                        if (notifGranted) {
                            "Đã cấp quyền đọc thông báo — hỗ trợ đồng bộ & trả lời nhanh Messenger / Zalo từ máy tính."
                        } else {
                            "Cần cấp quyền Truy cập thông báo (Notification Access) để đồng bộ và trả lời tin nhắn từ PC."
                        },
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Button(onClick = {
                        runCatching {
                            context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                        }
                    }) {
                        Icon(Icons.Default.Notifications, contentDescription = null)
                        Spacer(Modifier.padding(4.dp))
                        Text(if (notifGranted) "Cài đặt quyền thông báo" else "Cấp quyền đọc thông báo")
                    }

                    if (seenApps.isNotEmpty()) {
                        Spacer(Modifier.height(4.dp))
                        Text("Bộ lọc ứng dụng đồng bộ:", style = MaterialTheme.typography.labelMedium)
                        seenApps.forEach { (pkg, label) ->
                            val enabled = !blockedPkgs.contains(pkg)
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(label, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                                Switch(
                                    checked = enabled,
                                    onCheckedChange = { allow ->
                                        blockedPkgs = app.prefs.setNotificationPackageBlocked(pkg, !allow)
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
