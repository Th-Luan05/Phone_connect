package com.phoneconnect

import android.Manifest
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.KeyEvent
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Mouse
import androidx.compose.material.icons.filled.MusicNote
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Slideshow
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.phoneconnect.data.ConnectionStatus
import com.phoneconnect.data.QrPairingPayload
import com.phoneconnect.proto.v1.PresentationCommand
import com.phoneconnect.service.PhoneConnectService
import com.phoneconnect.ui.devices.DevicesScreen
import com.phoneconnect.ui.media.MediaScreen
import com.phoneconnect.ui.pairing.QrScannerScreen
import com.phoneconnect.ui.presentation.PresentationScreen
import com.phoneconnect.ui.tools.ToolsScreen
import com.phoneconnect.ui.touchpad.TouchpadScreen
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json

class MainActivity : ComponentActivity() {
    private var currentTabIndex = 0
    private var volumeKeysEnabled = true
    private val openFilePickerTrigger = MutableStateFlow(0L)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()

        val app = application as PhoneConnectApp
        volumeKeysEnabled = app.prefs.volumeKeysForSlides
        PhoneConnectService.start(this)
        handleIncomingIntent(intent)

        setContent {
            MaterialTheme(colorScheme = darkColorScheme()) {
                PhoneConnectRoot(
                    app = app,
                    openFilePickerTrigger = openFilePickerTrigger,
                    onTabChanged = { currentTabIndex = it },
                    onVolumeSlidesChanged = { enabled ->
                        volumeKeysEnabled = enabled
                        app.prefs.volumeKeysForSlides = enabled
                    },
                    onSendCurrentClipboard = { readAndSendClipboard() },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIncomingIntent(intent)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (currentTabIndex == NavTab.Slides.ordinal && volumeKeysEnabled) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                val app = application as PhoneConnectApp
                when (event.keyCode) {
                    KeyEvent.KEYCODE_VOLUME_UP -> {
                        app.controlClient.sendPresentation(PresentationCommand.PRESENTATION_COMMAND_NEXT)
                        hapticTick()
                        return true
                    }
                    KeyEvent.KEYCODE_VOLUME_DOWN -> {
                        app.controlClient.sendPresentation(PresentationCommand.PRESENTATION_COMMAND_PREV)
                        hapticTick()
                        return true
                    }
                }
            } else if (
                event.keyCode == KeyEvent.KEYCODE_VOLUME_UP ||
                event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN
            ) {
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    private fun readAndSendClipboard(silent: Boolean = false) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val text = cm?.primaryClip?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)?.coerceToText(this)?.toString()
        if (!text.isNullOrEmpty()) {
            (application as PhoneConnectApp).controlClient.sendClipboardText(text)
            if (!silent) {
                Toast.makeText(this, "Đã gửi Clipboard sang PC", Toast.LENGTH_SHORT).show()
            }
        } else if (!silent) {
            Toast.makeText(this, "Clipboard đang trống", Toast.LENGTH_SHORT).show()
        }
    }

    private fun handleIncomingIntent(intent: Intent?) {
        if (intent == null) return
        val app = application as PhoneConnectApp
        when (intent.action) {
            ACTION_OPEN_FILE_PICKER -> {
                openFilePickerTrigger.value = System.currentTimeMillis()
            }
            Intent.ACTION_SEND -> {
                @Suppress("DEPRECATION")
                val uri = intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
                val sharedText = intent.getStringExtra(Intent.EXTRA_TEXT)
                if (uri != null) {
                    app.fileTransfer.sendUris(listOf(uri))
                    Toast.makeText(this, "Đang gửi tệp sang PC…", Toast.LENGTH_SHORT).show()
                } else if (!sharedText.isNullOrBlank()) {
                    app.controlClient.sendClipboardText(sharedText)
                    Toast.makeText(this, "Đã gửi văn bản sang Clipboard PC", Toast.LENGTH_SHORT).show()
                }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                @Suppress("DEPRECATION")
                val uris = intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)
                if (!uris.isNullOrEmpty()) {
                    app.fileTransfer.sendUris(uris)
                    Toast.makeText(this, "Đang gửi ${uris.size} tệp sang PC…", Toast.LENGTH_SHORT).show()
                }
            }
        }
    }

    companion object {
        const val ACTION_OPEN_FILE_PICKER = "com.phoneconnect.ACTION_OPEN_FILE_PICKER"
    }

    private fun hapticTick() {
        val vibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            (getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }
        vibrator?.vibrate(VibrationEffect.createOneShot(25, VibrationEffect.DEFAULT_AMPLITUDE))
    }
}

private enum class NavTab(val label: String, val icon: ImageVector) {
    Home("Trang chủ", Icons.Default.Home),
    Touchpad("Chuột", Icons.Default.Mouse),
    Media("Media", Icons.Default.MusicNote),
    Slides("Trình chiếu", Icons.Default.Slideshow),
    Settings("Cài đặt", Icons.Default.Settings),
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PhoneConnectRoot(
    app: PhoneConnectApp,
    openFilePickerTrigger: StateFlow<Long>,
    onTabChanged: (Int) -> Unit,
    onVolumeSlidesChanged: (Boolean) -> Unit,
    onSendCurrentClipboard: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val json = remember { Json { ignoreUnknownKeys = true } }

    var selectedTab by remember { mutableIntStateOf(0) }
    var showQrScanner by remember { mutableStateOf(false) }
    var pairingMessage by remember { mutableStateOf<String?>(null) }
    var volumeSlides by remember { mutableStateOf(app.prefs.volumeKeysForSlides) }
    var homeExpandedRequest by remember { mutableStateOf<String?>(null) }
    var isPcCardExpanded by remember { mutableStateOf(false) }
    var isForeground by remember { mutableStateOf(true) }

    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> {
                    isForeground = true
                    app.controlClient.nudgeReconnect()
                }
                Lifecycle.Event.ON_STOP -> isForeground = false
                else -> {}
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            app.controlClient.updateUiSubscriptions(
                mediaLive = false,
                pcTelemetryLive = false,
                inputActive = false,
            )
            app.lanDiscovery.stop()
        }
    }

    val connectionState by app.controlClient.connectionState.collectAsState()
    val pcTelemetry by app.controlClient.pcTelemetry.collectAsState()
    val pairedPcs by app.controlClient.pairedPcs.collectAsState()

    // On-Demand Feature Subscription & Discovery lifecycle:
    // - Media live updates run ONLY while foregrounded on the Media tab
    // - PC Telemetry runs ONLY while foregrounded on Home tab with the PC card expanded
    // - LAN Discovery runs ONLY while foregrounded on Settings tab or when not yet connected
    LaunchedEffect(isForeground, selectedTab, isPcCardExpanded, connectionState.status) {
        val mediaLive = isForeground && selectedTab == NavTab.Media.ordinal
        val pcTelLive = isForeground && selectedTab == NavTab.Home.ordinal && isPcCardExpanded
        val inputActive = isForeground && (
            selectedTab == NavTab.Touchpad.ordinal || selectedTab == NavTab.Slides.ordinal
            )
        app.controlClient.updateUiSubscriptions(
            mediaLive = mediaLive,
            pcTelemetryLive = pcTelLive,
            inputActive = inputActive,
        )

        val needDiscovery = isForeground && (
            selectedTab == NavTab.Settings.ordinal ||
                connectionState.status != ConnectionStatus.CONNECTED
            )
        if (needDiscovery) {
            app.lanDiscovery.start()
        } else {
            app.lanDiscovery.stop()
        }
    }
    val discoveredPcs by app.lanDiscovery.discovered.collectAsState()
    val mediaState by app.controlClient.mediaState.collectAsState()
    val volumeState by app.controlClient.volumeState.collectAsState()
    val clipboardState by app.controlClient.clipboardState.collectAsState()
    val fileTransferState by app.fileTransfer.state.collectAsState()
    val presets by app.controlClient.presets.collectAsState()
    val oneshotEnabled by app.controlClient.oneshotEnabled.collectAsState()
    val lastCommandOutput by app.controlClient.lastCommandOutput.collectAsState()

    val notifPermLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) {}

    LaunchedEffect(Unit) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(app, Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    val pickFilesLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments()
    ) { uris ->
        if (uris.isNotEmpty()) {
            app.fileTransfer.sendUris(uris)
        }
    }

    val openFileTriggerVal by openFilePickerTrigger.collectAsState()
    LaunchedEffect(openFileTriggerVal) {
        if (openFileTriggerVal > 0L) {
            selectedTab = NavTab.Home.ordinal
            homeExpandedRequest = "files"
            onTabChanged(NavTab.Home.ordinal)
            pickFilesLauncher.launch(arrayOf("*/*"))
        }
    }

    val pickFolderLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenDocumentTree()
    ) { treeUri ->
        if (treeUri != null) {
            app.fileTransfer.sendFolderTree(treeUri)
        }
    }

    if (showQrScanner) {
        QrScannerScreen(
            onQrDetected = { raw ->
                showQrScanner = false
                scope.launch {
                    val parsed = runCatching { json.decodeFromString<QrPairingPayload>(raw) }.getOrNull()
                    if (parsed == null) {
                        pairingMessage = "Mã QR không hợp lệ"
                        return@launch
                    }
                    pairingMessage = "Đang ghép đôi với ${parsed.deviceName}…"
                    val res = app.controlClient.pairWithQr(parsed)
                    pairingMessage = res.fold(
                        onSuccess = { "Đã ghép đôi thành công với ${it.deviceName}" },
                        onFailure = { "Ghép đôi thất bại: ${it.message}" },
                    )
                }
            },
            onClose = { showQrScanner = false },
        )
        return
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    val dotColor = when (connectionState.status) {
                        ConnectionStatus.CONNECTED -> Color(0xFF22C55E)
                        ConnectionStatus.CONNECTING -> Color(0xFFF59E0B)
                        ConnectionStatus.ERROR -> Color(0xFFEF4444)
                        ConnectionStatus.DISCONNECTED -> Color(0xFF94A3B8)
                    }
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("Phone Connect")
                        Box(
                            modifier = Modifier
                                .size(10.dp)
                                .clip(CircleShape)
                                .background(dotColor),
                        )
                    }
                }
            )
        },
        bottomBar = {
            NavigationBar {
                NavTab.entries.forEachIndexed { idx, tab ->
                    NavigationBarItem(
                        selected = selectedTab == idx,
                        onClick = {
                            selectedTab = idx
                            onTabChanged(idx)
                        },
                        icon = { Icon(tab.icon, contentDescription = tab.label) },
                        label = { Text(tab.label) },
                    )
                }
            }
        },
    ) { innerPadding ->
        when (NavTab.entries[selectedTab]) {
            NavTab.Home -> DevicesScreen(
                padding = innerPadding,
                connectionState = connectionState,
                pcTelemetry = pcTelemetry,
                pairedPcs = pairedPcs,
                pairingMessage = pairingMessage,
                clipboardState = clipboardState,
                fileTransferState = fileTransferState,
                presets = presets,
                oneshotEnabled = oneshotEnabled,
                lastCommandOutput = lastCommandOutput,
                onScanQrClick = { showQrScanner = true },
                onRefreshDiscovery = { app.lanDiscovery.refresh() },
                onSelectPairedPc = { app.controlClient.selectAndConnectPc(it) },
                onUnpairPc = { app.controlClient.unpairPc(it) },
                onSendCurrentClipboard = onSendCurrentClipboard,
                onSendManualClipboard = { app.controlClient.sendClipboardText(it) },
                onPickFiles = { pickFilesLauncher.launch(arrayOf("*/*")) },
                onPickFolder = { pickFolderLauncher.launch(null) },
                onCancelTransfer = { app.fileTransfer.cancelActive() },
                onRefreshPresets = { app.controlClient.requestCommandList() },
                onRunPreset = { app.controlClient.runPresetCommand(it) },
                onRunOneshot = { app.controlClient.runOneshotCommand(it) },
                onPcCardExpandedChanged = { isPcCardExpanded = it },
                onCommandsExpanded = { app.controlClient.requestCommandList() },
                initialExpandedKey = homeExpandedRequest,
                onExpandedKeyConsumed = { homeExpandedRequest = null },
            )

            NavTab.Touchpad -> TouchpadScreen(
                padding = innerPadding,
                initialSensitivity = app.prefs.touchpadSensitivity,
                onSensitivityChange = { app.prefs.touchpadSensitivity = it },
                onMove = { dx, dy -> app.controlClient.sendMouseMove(dx, dy) },
                onButton = { btn, act -> app.controlClient.sendMouseButton(btn, act) },
                onScroll = { dx, dy -> app.controlClient.sendMouseScroll(dx, dy) },
            )

            NavTab.Media -> MediaScreen(
                padding = innerPadding,
                mediaState = mediaState,
                volumeState = volumeState,
                onRefresh = {
                    app.controlClient.requestMediaState()
                    app.controlClient.sendVolumeSet(delta = 0f)
                },
                onAction = { id, act -> app.controlClient.sendMediaAction(id, act) },
                onSeek = { id, pos -> app.controlClient.sendMediaSeek(id, pos) },
                onVolumeSet = { lvl, muted -> app.controlClient.sendVolumeSet(level = lvl, muted = muted) },
            )

            NavTab.Slides -> PresentationScreen(
                padding = innerPadding,
                volumeKeysEnabled = volumeSlides,
                onVolumeKeysToggle = {
                    volumeSlides = it
                    onVolumeSlidesChanged(it)
                },
                onCommand = { app.controlClient.sendPresentation(it) },
            )

            NavTab.Settings -> ToolsScreen(
                padding = innerPadding,
                connectionState = connectionState,
                discoveredPcs = discoveredPcs,
                pairingMessage = pairingMessage,
                onScanQrClick = { showQrScanner = true },
                onRefreshDiscovery = { app.lanDiscovery.refresh() },
                onPairPinPc = { pc ->
                    scope.launch {
                        pairingMessage = "Đang gửi yêu cầu PIN tới ${pc.deviceName} — hãy xác nhận trên PC…"
                        val res = app.controlClient.pairWithPin(pc.host, pc.controlPort, pc.dataPort)
                        pairingMessage = res.fold(
                            onSuccess = { "Đã ghép đôi PIN thành công với ${it.deviceName}" },
                            onFailure = { "Ghép đôi PIN thất bại: ${it.message}" },
                        )
                    }
                },
            )
        }
    }
}
