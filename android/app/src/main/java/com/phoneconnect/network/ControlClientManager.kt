package com.phoneconnect.network

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.util.Log
import com.phoneconnect.data.AppPreferences
import com.phoneconnect.data.ClipboardUiState
import com.phoneconnect.data.CommandOutputUi
import com.phoneconnect.data.ConnectionStatus
import com.phoneconnect.data.ConnectionUiState
import com.phoneconnect.data.PairedPc
import com.phoneconnect.data.QrPairingPayload
import com.phoneconnect.data.TlsIdentity
import com.phoneconnect.proto.v1.ClipboardSync
import com.phoneconnect.proto.v1.CommandExecRequest
import com.phoneconnect.proto.v1.CommandListRequest
import com.phoneconnect.proto.v1.Envelope
import com.phoneconnect.proto.v1.FeatureSubscription
import com.phoneconnect.proto.v1.FileCancel
import com.phoneconnect.proto.v1.FileOffer
import com.phoneconnect.proto.v1.FileOfferAck
import com.phoneconnect.proto.v1.FindPhoneCommand
import com.phoneconnect.proto.v1.FindPhoneStatus
import com.phoneconnect.proto.v1.Hello
import com.phoneconnect.proto.v1.MediaActionType
import com.phoneconnect.proto.v1.MediaCommand
import com.phoneconnect.proto.v1.MediaStateUpdate
import com.phoneconnect.proto.v1.MouseButton
import com.phoneconnect.proto.v1.MouseButtonAction
import com.phoneconnect.proto.v1.MouseButtonEvent
import com.phoneconnect.proto.v1.MouseEvent
import com.phoneconnect.proto.v1.MouseMove
import com.phoneconnect.proto.v1.MouseScroll
import com.phoneconnect.proto.v1.NotificationDismiss
import com.phoneconnect.proto.v1.NotificationEvent
import com.phoneconnect.proto.v1.NotificationReplyResponse
import com.phoneconnect.proto.v1.PairRequest
import com.phoneconnect.proto.v1.PairingMethod
import com.phoneconnect.proto.v1.PcTelemetryUpdate
import com.phoneconnect.proto.v1.Ping
import com.phoneconnect.proto.v1.Platform
import com.phoneconnect.proto.v1.PresentationAction
import com.phoneconnect.proto.v1.PresentationCommand
import com.phoneconnect.proto.v1.PresetCommand
import com.phoneconnect.proto.v1.VolumeSet
import com.phoneconnect.proto.v1.VolumeUpdate
import com.phoneconnect.service.FindPhoneController
import com.phoneconnect.service.PhoneNotificationListener
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import javax.net.ssl.SSLSocket

class ControlClientManager(
    private val context: Context,
    val prefs: AppPreferences,
    private val scope: CoroutineScope,
) {
    private val _connectionState = MutableStateFlow(ConnectionUiState())
    val connectionState: StateFlow<ConnectionUiState> = _connectionState.asStateFlow()

    private val _pairedPcs = MutableStateFlow(prefs.getPairedPcs())
    val pairedPcs: StateFlow<List<PairedPc>> = _pairedPcs.asStateFlow()

    private val _mediaState = MutableStateFlow(MediaStateUpdate.getDefaultInstance())
    val mediaState: StateFlow<MediaStateUpdate> = _mediaState.asStateFlow()

    private val _volumeState = MutableStateFlow(VolumeUpdate.getDefaultInstance())
    val volumeState: StateFlow<VolumeUpdate> = _volumeState.asStateFlow()

    private val _clipboardState = MutableStateFlow(ClipboardUiState())
    val clipboardState: StateFlow<ClipboardUiState> = _clipboardState.asStateFlow()

    private val _presets = MutableStateFlow<List<PresetCommand>>(emptyList())
    val presets: StateFlow<List<PresetCommand>> = _presets.asStateFlow()

    private val _oneshotEnabled = MutableStateFlow(false)
    val oneshotEnabled: StateFlow<Boolean> = _oneshotEnabled.asStateFlow()

    private val _lastCommandOutput = MutableStateFlow<CommandOutputUi?>(null)
    val lastCommandOutput: StateFlow<CommandOutputUi?> = _lastCommandOutput.asStateFlow()

    private val _pcTelemetry = MutableStateFlow<PcTelemetryUpdate?>(null)
    val pcTelemetry: StateFlow<PcTelemetryUpdate?> = _pcTelemetry.asStateFlow()

    private val _desktopWantsPhoneTelemetry = MutableStateFlow(false)
    val desktopWantsPhoneTelemetry: StateFlow<Boolean> = _desktopWantsPhoneTelemetry.asStateFlow()

    @Volatile
    private var desiredMediaLive = false

    @Volatile
    private var desiredPcTelemetryLive = false

    @Volatile
    private var desiredInputActive = false

    private val writeMutex = Mutex()
    private val nextId = AtomicLong(1)
    private var lastClipboardHash: String? = null

    @Volatile
    private var activeSocket: SSLSocket? = null

    @Volatile
    private var activeOut: DataOutputStream? = null

    private var connectionJob: Job? = null
    private var lanDiscovery: LanDiscovery? = null
    private val reconnectNudge = kotlinx.coroutines.channels.Channel<Unit>(kotlinx.coroutines.channels.Channel.CONFLATED)
    private val pendingFileAcks = ConcurrentHashMap<String, CompletableDeferred<FileOfferAck>>()
    private val albumArtCache = ConcurrentHashMap<String, com.google.protobuf.ByteString>()

    fun attachDiscovery(discovery: LanDiscovery) {
        this.lanDiscovery = discovery
    }

    /**
     * Wakes up the background reconnect loop immediately (e.g., when Wi-Fi connects
     * or the user brings the app to foreground) and restarts from the fast phase.
     */
    fun nudgeReconnect() {
        val status = _connectionState.value.status
        if (status == ConnectionStatus.CONNECTED) return
        if (connectionJob?.isActive == true) {
            reconnectNudge.trySend(Unit)
        } else {
            connectActivePc()
        }
    }

    fun connectActivePc() {
        val pcs = prefs.getPairedPcs()
        _pairedPcs.value = pcs
        val target = pcs.firstOrNull { it.deviceId == prefs.activePcId } ?: pcs.firstOrNull()
        if (target != null) {
            connectToPc(target)
        } else {
            _connectionState.value = ConnectionUiState(
                status = ConnectionStatus.DISCONNECTED,
                activePc = null,
                statusMessage = "Chưa có PC nào được ghép đôi",
            )
        }
    }

    fun selectAndConnectPc(pc: PairedPc) {
        prefs.activePcId = pc.deviceId
        connectToPc(pc)
    }

    fun unpairPc(deviceId: String) {
        val remaining = prefs.removePairedPc(deviceId)
        _pairedPcs.value = remaining
        if (_connectionState.value.activePc?.deviceId == deviceId) {
            disconnect()
            remaining.firstOrNull()?.let { connectToPc(it) }
        }
    }

    fun disconnect() {
        connectionJob?.cancel()
        connectionJob = null
        closeSocketQuietly()
        _connectionState.value = ConnectionUiState(
            status = ConnectionStatus.DISCONNECTED,
            activePc = _connectionState.value.activePc,
            statusMessage = "Đã ngắt kết nối",
        )
    }

    /**
     * Pairs with Desktop using the single-use QR payload over TLS 1.3 (pinned fingerprint).
     */
    suspend fun pairWithQr(qr: QrPairingPayload): Result<PairedPc> = withContext(Dispatchers.IO) {
        var lastErr: Throwable? = null
        val candidates = qr.ips.ifEmpty { listOf("127.0.0.1") }
        for (ip in candidates) {
            try {
                val sslCtx = TlsIdentity.buildClientSslContext(qr.certFingerprintSha256)
                val sock = (sslCtx.socketFactory.createSocket() as SSLSocket).apply {
                    tcpNoDelay = true
                    enabledProtocols = arrayOf("TLSv1.3")
                    connect(InetSocketAddress(ip, qr.port), 5000)
                    startHandshake()
                }
                sock.use { s ->
                    val out = DataOutputStream(s.outputStream)
                    val input = DataInputStream(s.inputStream)

                    val reqEnv = newEnvelopeBuilder()
                        .setPairRequest(
                            PairRequest.newBuilder()
                                .setDeviceId(prefs.deviceId)
                                .setDeviceName(prefs.deviceName)
                                .setPlatform(Platform.PLATFORM_ANDROID)
                                .setMethod(PairingMethod.PAIRING_METHOD_QR_TOKEN)
                                .setPairingToken(qr.pairingToken)
                                .setCertFingerprintSha256(TlsIdentity.clientFingerprintSha256())
                        )
                        .build()
                    ProtoFraming.writeFrame(out, reqEnv)

                    val respEnv = Envelope.parseFrom(ProtoFraming.readFrameBytes(input))
                    val pairResp = respEnv.pairResponse
                    if (!pairResp.accepted) {
                        return@withContext Result.failure(
                            IllegalStateException(pairResp.reason.ifBlank { "Ghép đôi bị từ chối" })
                        )
                    }

                    val paired = PairedPc(
                        deviceId = pairResp.hostDeviceId.ifBlank { qr.deviceId },
                        deviceName = pairResp.hostDeviceName.ifBlank { qr.deviceName },
                        host = ip,
                        controlPort = qr.port,
                        certFingerprintSha256 = qr.certFingerprintSha256,
                    )
                    _pairedPcs.value = prefs.upsertPairedPc(paired)
                    connectToPc(paired)
                    return@withContext Result.success(paired)
                }
            } catch (e: Throwable) {
                lastErr = e
            }
        }
        Result.failure(lastErr ?: IllegalStateException("Không thể kết nối tới Desktop"))
    }

    /**
     * Pairs with a discovered PC using the 6-digit SAS PIN confirmation flow.
     */
    suspend fun pairWithPin(host: String, port: Int, dataPort: Int): Result<PairedPc> =
        withContext(Dispatchers.IO) {
            runCatching {
                var observedServerFp = ""
                val sslCtx = TlsIdentity.buildClientSslContext(null) { fp ->
                    observedServerFp = fp
                }
                val sock = (sslCtx.socketFactory.createSocket() as SSLSocket).apply {
                    tcpNoDelay = true
                    enabledProtocols = arrayOf("TLSv1.3")
                    connect(InetSocketAddress(host, port), 5000)
                    startHandshake()
                }
                sock.use { s ->
                    val out = DataOutputStream(s.outputStream)
                    val input = DataInputStream(s.inputStream)

                    val reqEnv = newEnvelopeBuilder()
                        .setPairRequest(
                            PairRequest.newBuilder()
                                .setDeviceId(prefs.deviceId)
                                .setDeviceName(prefs.deviceName)
                                .setPlatform(Platform.PLATFORM_ANDROID)
                                .setMethod(PairingMethod.PAIRING_METHOD_PIN_SAS)
                                .setCertFingerprintSha256(TlsIdentity.clientFingerprintSha256())
                        )
                        .build()
                    ProtoFraming.writeFrame(out, reqEnv)

                    val respEnv = Envelope.parseFrom(ProtoFraming.readFrameBytes(input))
                    val pairResp = respEnv.pairResponse
                    if (!pairResp.accepted) {
                        error(pairResp.reason.ifBlank { "Ghép đôi PIN bị từ chối" })
                    }

                    val paired = PairedPc(
                        deviceId = pairResp.hostDeviceId,
                        deviceName = pairResp.hostDeviceName.ifBlank { host },
                        host = host,
                        controlPort = port,
                        dataPort = dataPort,
                        certFingerprintSha256 = observedServerFp,
                    )
                    _pairedPcs.value = prefs.upsertPairedPc(paired)
                    connectToPc(paired)
                    paired
                }
            }
        }

    fun connectToPc(pc: PairedPc) {
        connectionJob?.cancel()
        closeSocketQuietly()

        connectionJob = scope.launch(Dispatchers.IO) {
            var preferredPc = pc
            var phaseStartMs = System.currentTimeMillis()
            var lowPowerBackoffMs = 15_000L

            while (isActive) {
                val allPaired = prefs.getPairedPcs().ifEmpty { listOf(preferredPc) }
                _pairedPcs.value = allPaired
                val elapsedMs = System.currentTimeMillis() - phaseStartMs

                // Choose candidate PCs for this attempt based on the 3-phase schedule:
                // - Phase 1 (0..3s): retry ONLY preferredPc (avoid switching on transient Wi-Fi blips)
                // - Phase 2 (3..30s): UDP probe to refresh DHCP IPs, then try ALL paired PCs
                // - Phase 3 (>30s): battery-saver backoff (15s -> 30s -> 60s), one probe + cycle paired PCs
                val candidates: List<PairedPc> = if (elapsedMs < QUICK_RETRY_SAME_PC_MS) {
                    listOf(preferredPc)
                } else {
                    val discovered = lanDiscovery?.probeOnce(timeoutMs = 1200L).orEmpty()
                    buildOrderedCandidates(preferredPc, allPaired, discovered)
                }

                var connectedSocket: SSLSocket? = null
                var connectedPc: PairedPc? = null

                for (candidate in candidates) {
                    if (!isActive) break
                    _connectionState.value = ConnectionUiState(
                        status = ConnectionStatus.CONNECTING,
                        activePc = candidate,
                        statusMessage = "Đang kết nối tới ${candidate.deviceName} (${candidate.host})…",
                    )

                    val connectTimeoutMs = if (elapsedMs < QUICK_RETRY_SAME_PC_MS) 2500 else 2000
                    try {
                        val sslCtx = TlsIdentity.buildClientSslContext(candidate.certFingerprintSha256)
                        val sock = (sslCtx.socketFactory.createSocket() as SSLSocket).apply {
                            tcpNoDelay = true
                            keepAlive = true
                            enabledProtocols = arrayOf("TLSv1.3")
                            connect(InetSocketAddress(candidate.host, candidate.controlPort), connectTimeoutMs)
                            startHandshake()
                        }
                        connectedSocket = sock
                        connectedPc = candidate
                        break
                    } catch (e: Throwable) {
                        Log.d(TAG, "Connect failed for ${candidate.deviceName} (${candidate.host}): ${e.message}")
                        // If still inside Phase 1 (0..3s) and preferredPc failed, move promptly
                        if (elapsedMs < QUICK_RETRY_SAME_PC_MS) {
                            break
                        }
                    }
                }

                if (connectedSocket == null || connectedPc == null) {
                    val totalElapsed = System.currentTimeMillis() - phaseStartMs
                    val sleepMs = when {
                        totalElapsed < QUICK_RETRY_SAME_PC_MS -> 1000L
                        totalElapsed < FAILOVER_WINDOW_MS -> 2000L
                        else -> {
                            val current = lowPowerBackoffMs
                            lowPowerBackoffMs = (lowPowerBackoffMs * 2).coerceAtMost(MAX_LOW_POWER_BACKOFF_MS)
                            current
                        }
                    }
                    _connectionState.value = ConnectionUiState(
                        status = ConnectionStatus.ERROR,
                        activePc = preferredPc,
                        statusMessage = if (totalElapsed < FAILOVER_WINDOW_MS) {
                            "Đang tự tìm máy tính đã ghép đôi…"
                        } else {
                            "Không tìm thấy PC nào đang bật. Tự thử lại sau ${sleepMs / 1000}s…"
                        },
                    )
                    val nudged = kotlinx.coroutines.withTimeoutOrNull(sleepMs) {
                        reconnectNudge.receive()
                        true
                    } ?: false
                    if (nudged) {
                        // Reset to fast phase when Wi-Fi becomes available or app opens
                        phaseStartMs = System.currentTimeMillis()
                        lowPowerBackoffMs = 15_000L
                    }
                    continue
                }

                // Connected! Persist updated IP/port (e.g., DHCP change) and lock onto this PC.
                val pcNow = connectedPc
                preferredPc = pcNow
                _pairedPcs.value = prefs.upsertPairedPc(pcNow)
                prefs.activePcId = pcNow.deviceId

                try {
                    activeSocket = connectedSocket
                    activeOut = DataOutputStream(connectedSocket.outputStream)
                    val input = DataInputStream(connectedSocket.inputStream)

                    phaseStartMs = System.currentTimeMillis()
                    lowPowerBackoffMs = 15_000L
                    _connectionState.value = ConnectionUiState(
                        status = ConnectionStatus.CONNECTED,
                        activePc = pcNow,
                        statusMessage = "Đã kết nối với ${pcNow.deviceName}",
                    )

                    // Send Hello + sync current active UI subscriptions (no unnecessary polling on connect)
                    sendEnvelope(
                        newEnvelopeBuilder()
                            .setHello(
                                Hello.newBuilder()
                                    .setDeviceId(prefs.deviceId)
                                    .setDeviceName(prefs.deviceName)
                                    .setPlatform(Platform.PLATFORM_ANDROID)
                                    .setProtocolVersion(1)
                            )
                            .build()
                    )
                    sendCurrentSubscriptions()

                    // Lightweight 30s Heartbeat to keep TLS connection alive in background
                    val pingJob = launch {
                        var seq = 1L
                        while (isActive) {
                            delay(30_000)
                            sendEnvelope(
                                newEnvelopeBuilder()
                                    .setPing(Ping.newBuilder().setSeq(seq++))
                                    .build()
                            )
                        }
                    }

                    // On-demand Phone Telemetry: ONLY polls every 15s while Desktop window is visible!
                    val phoneTelJob = launch {
                        var periodicJob: Job? = null
                        _desktopWantsPhoneTelemetry.collect { wantsLive ->
                            periodicJob?.cancel()
                            periodicJob = null
                            if (wantsLive) {
                                periodicJob = launch {
                                    while (isActive) {
                                        runCatching {
                                            val tel = PhoneTelemetryCollector.collect(context)
                                            sendEnvelope(newEnvelopeBuilder().setPhoneTelemetry(tel).build())
                                        }
                                        delay(15_000)
                                    }
                                }
                            }
                        }
                    }

                    try {
                        while (isActive) {
                            val bytes = ProtoFraming.readFrameBytes(input)
                            val env = Envelope.parseFrom(bytes)
                            handleInboundEnvelope(pcNow, env)
                        }
                    } finally {
                        pingJob.cancel()
                        phoneTelJob.cancel()
                    }
                } catch (e: Throwable) {
                    Log.w(TAG, "Control connection dropped: ${e.message}")
                    closeSocketQuietly()
                    // Start fresh 3-phase reconnect timer from this drop
                    phaseStartMs = System.currentTimeMillis()
                    lowPowerBackoffMs = 15_000L
                    _connectionState.value = ConnectionUiState(
                        status = ConnectionStatus.ERROR,
                        activePc = pcNow,
                        statusMessage = "Mất kết nối với ${pcNow.deviceName}. Đang tự kết nối lại…",
                    )
                    delay(1000L)
                }
            }
        }
    }

    /**
     * Orders failover candidates so freshly discovered paired PCs (with up-to-date DHCP IPs)
     * are tried first, followed by saved paired PCs sorted with `preferredPc` first.
     */
    private fun buildOrderedCandidates(
        preferredPc: PairedPc,
        allPaired: List<PairedPc>,
        discovered: List<com.phoneconnect.data.DiscoveredPc>,
    ): List<PairedPc> {
        val result = mutableListOf<PairedPc>()
        val seenKeys = mutableSetOf<String>()

        fun addCandidate(pc: PairedPc) {
            val key = "${pc.deviceId}@${pc.host}:${pc.controlPort}"
            if (seenKeys.add(key)) {
                result.add(pc)
            }
        }

        // 1. Freshly discovered peers matching any paired PC (updated IP/port!)
        for (d in discovered) {
            val matched = allPaired.firstOrNull {
                it.deviceId == d.deviceId ||
                    (d.certFingerprintSha256.isNotEmpty() &&
                        it.certFingerprintSha256.equals(d.certFingerprintSha256, ignoreCase = true))
            } ?: continue
            addCandidate(
                matched.copy(
                    host = d.host,
                    controlPort = d.controlPort,
                    dataPort = if (d.dataPort > 0) d.dataPort else matched.dataPort,
                )
            )
        }

        // 2. Fallback to saved paired PCs (preferredPc first, then others)
        addCandidate(preferredPc)
        allPaired
            .sortedByDescending { it.pairedAtMs }
            .forEach { addCandidate(it) }

        return result
    }

    private fun handleInboundEnvelope(pc: PairedPc, env: Envelope) {
        when (env.payloadCase) {
            Envelope.PayloadCase.HELLO -> {
                val dataPort = env.hello.dataPort
                if (dataPort > 0 && dataPort != pc.dataPort) {
                    val updated = pc.copy(dataPort = dataPort)
                    _pairedPcs.value = prefs.upsertPairedPc(updated)
                    _connectionState.value = _connectionState.value.copy(activePc = updated)
                }
            }
            Envelope.PayloadCase.CLIPBOARD_SYNC -> {
                val sync = env.clipboardSync
                val hash = TlsIdentity.sha256Hex(sync.text.toByteArray(Charsets.UTF_8))
                if (hash != lastClipboardHash) {
                    lastClipboardHash = hash
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText("PhoneConnect", sync.text))
                    _clipboardState.value = ClipboardUiState(
                        lastText = sync.text,
                        isUrl = sync.isUrl,
                        fromPc = true,
                        updatedAtMs = System.currentTimeMillis(),
                    )
                }
            }
            Envelope.PayloadCase.MEDIA_STATE_UPDATE -> {
                val incoming = env.mediaStateUpdate
                val mergedPlayers = incoming.playersList.map { p ->
                    val hash = p.albumArtHash
                    if (hash.isNotEmpty()) {
                        if (!p.albumArt.isEmpty) {
                            albumArtCache[hash] = p.albumArt
                            p
                        } else {
                            val cached = albumArtCache[hash]
                            if (cached != null) p.toBuilder().setAlbumArt(cached).build() else p
                        }
                    } else {
                        p
                    }
                }
                _mediaState.value = incoming.toBuilder()
                    .clearPlayers()
                    .addAllPlayers(mergedPlayers)
                    .build()
            }
            Envelope.PayloadCase.VOLUME_UPDATE -> {
                _volumeState.value = env.volumeUpdate
            }
            Envelope.PayloadCase.COMMAND_LIST_RESPONSE -> {
                _presets.value = env.commandListResponse.presetsList
                _oneshotEnabled.value = env.commandListResponse.oneshotEnabled
            }
            Envelope.PayloadCase.COMMAND_EXEC_RESPONSE -> {
                val r = env.commandExecResponse
                _lastCommandOutput.value = CommandOutputUi(
                    executed = r.executed,
                    exitCode = r.exitCode,
                    stdout = r.stdoutText,
                    stderr = r.stderrText,
                    errorMessage = r.errorMessage,
                )
            }
            Envelope.PayloadCase.FILE_OFFER_ACK -> {
                val ack = env.fileOfferAck
                pendingFileAcks.remove(ack.transferId)?.complete(ack)
            }
            Envelope.PayloadCase.PC_TELEMETRY -> {
                _pcTelemetry.value = env.pcTelemetry
            }
            Envelope.PayloadCase.FIND_PHONE_REQUEST -> {
                val req = env.findPhoneRequest
                when (req.command) {
                    FindPhoneCommand.FIND_PHONE_COMMAND_START ->
                        FindPhoneController.startRinging(context, req.enableFlash)
                    FindPhoneCommand.FIND_PHONE_COMMAND_STOP ->
                        FindPhoneController.stopRinging(context)
                    else -> {}
                }
            }
            Envelope.PayloadCase.NOTIFICATION_EVENT -> {
                PhoneNotificationListener.showPcNotification(context, prefs.deviceId, env.notificationEvent)
            }
            Envelope.PayloadCase.NOTIFICATION_DISMISS -> {
                PhoneNotificationListener.dismissByKey(context, env.notificationDismiss.notificationKey)
            }
            Envelope.PayloadCase.NOTIFICATION_REPLY_REQUEST -> {
                val resp = PhoneNotificationListener.executeInlineReply(context, env.notificationReplyRequest)
                sendNotificationReplyResponse(resp)
            }
            Envelope.PayloadCase.FEATURE_SUBSCRIPTION -> {
                _desktopWantsPhoneTelemetry.value = env.featureSubscription.phoneTelemetryLive
            }
            else -> {}
        }
    }

    // ------------------------------------------------------------------------
    // Outbound Feature Commands
    // ------------------------------------------------------------------------
    fun sendMouseMove(dx: Float, dy: Float) {
        sendAsync(
            newEnvelopeBuilder()
                .setMouseEvent(
                    MouseEvent.newBuilder()
                        .setMove(MouseMove.newBuilder().setDx(dx).setDy(dy))
                )
                .build()
        )
    }

    fun sendMouseButton(button: MouseButton, action: MouseButtonAction) {
        sendAsync(
            newEnvelopeBuilder()
                .setMouseEvent(
                    MouseEvent.newBuilder()
                        .setButton(
                            MouseButtonEvent.newBuilder().setButton(button).setAction(action)
                        )
                )
                .build()
        )
    }

    fun sendMouseScroll(dx: Float, dy: Float) {
        sendAsync(
            newEnvelopeBuilder()
                .setMouseEvent(
                    MouseEvent.newBuilder()
                        .setScroll(MouseScroll.newBuilder().setDx(dx).setDy(dy))
                )
                .build()
        )
    }

    fun sendPresentation(cmd: PresentationCommand) {
        sendAsync(
            newEnvelopeBuilder()
                .setPresentationAction(PresentationAction.newBuilder().setCommand(cmd))
                .build()
        )
    }

    fun requestMediaState() {
        sendAsync(
            newEnvelopeBuilder()
                .setMediaCommand(MediaCommand.newBuilder().setSelectActive(false))
                .build()
        )
    }

    fun sendMediaAction(playerId: String, action: MediaActionType) {
        sendAsync(
            newEnvelopeBuilder()
                .setMediaCommand(
                    MediaCommand.newBuilder().setPlayerId(playerId).setAction(action)
                )
                .build()
        )
    }

    fun sendMediaSeek(playerId: String, positionMs: Long) {
        sendAsync(
            newEnvelopeBuilder()
                .setMediaCommand(
                    MediaCommand.newBuilder().setPlayerId(playerId).setSeekPositionMs(positionMs)
                )
                .build()
        )
    }

    fun sendVolumeSet(level: Float? = null, muted: Boolean? = null, delta: Float? = null) {
        val builder = VolumeSet.newBuilder()
        if (level != null) builder.level = level
        if (muted != null) builder.muted = muted
        if (delta != null) builder.delta = delta
        sendAsync(newEnvelopeBuilder().setVolumeSet(builder).build())
    }

    fun sendClipboardText(text: String) {
        if (text.isEmpty() || text.toByteArray(Charsets.UTF_8).size > 1024 * 1024) return
        val hash = TlsIdentity.sha256Hex(text.toByteArray(Charsets.UTF_8))
        lastClipboardHash = hash
        val trimmed = text.trim()
        val isUrl = (trimmed.startsWith("https://") || trimmed.startsWith("http://")) &&
            !trimmed.any { it.isWhitespace() }
        _clipboardState.value = ClipboardUiState(
            lastText = text,
            isUrl = isUrl,
            fromPc = false,
            updatedAtMs = System.currentTimeMillis(),
        )
        sendAsync(
            newEnvelopeBuilder()
                .setClipboardSync(
                    ClipboardSync.newBuilder()
                        .setText(text)
                        .setSha256(hash)
                        .setOriginDeviceId(prefs.deviceId)
                        .setIsUrl(isUrl)
                )
                .build()
        )
    }

    fun requestCommandList() {
        sendAsync(
            newEnvelopeBuilder()
                .setCommandListRequest(CommandListRequest.getDefaultInstance())
                .build()
        )
    }

    fun runPresetCommand(commandId: String) {
        sendAsync(
            newEnvelopeBuilder()
                .setCommandExecRequest(
                    CommandExecRequest.newBuilder().setPresetCommandId(commandId)
                )
                .build()
        )
    }

    fun runOneshotCommand(cmd: String) {
        sendAsync(
            newEnvelopeBuilder()
                .setCommandExecRequest(
                    CommandExecRequest.newBuilder().setOneshotCommand(cmd).setTimeoutSecs(30)
                )
                .build()
        )
    }

    suspend fun sendFileOfferAndAwaitAck(offer: FileOffer): FileOfferAck {
        val deferred = CompletableDeferred<FileOfferAck>()
        pendingFileAcks[offer.transferId] = deferred
        sendEnvelope(newEnvelopeBuilder().setFileOffer(offer).build())
        return withTimeout(15_000) { deferred.await() }
    }

    fun updateUiSubscriptions(
        mediaLive: Boolean,
        pcTelemetryLive: Boolean,
        inputActive: Boolean,
    ) {
        if (desiredMediaLive == mediaLive &&
            desiredPcTelemetryLive == pcTelemetryLive &&
            desiredInputActive == inputActive
        ) return
        desiredMediaLive = mediaLive
        desiredPcTelemetryLive = pcTelemetryLive
        desiredInputActive = inputActive
        sendCurrentSubscriptions()
    }

    private fun sendCurrentSubscriptions() {
        sendAsync(
            newEnvelopeBuilder()
                .setFeatureSubscription(
                    FeatureSubscription.newBuilder()
                        .setMediaLive(desiredMediaLive)
                        .setPcTelemetryLive(desiredPcTelemetryLive)
                        .setPhoneTelemetryLive(false)
                        .setInputActive(desiredInputActive)
                )
                .build()
        )
    }

    fun sendNotificationEvent(event: NotificationEvent) {
        sendAsync(newEnvelopeBuilder().setNotificationEvent(event).build())
    }

    fun sendNotificationDismiss(notificationKey: String) {
        sendAsync(
            newEnvelopeBuilder()
                .setNotificationDismiss(
                    NotificationDismiss.newBuilder()
                        .setNotificationKey(notificationKey)
                        .setOriginDeviceId(prefs.deviceId)
                )
                .build()
        )
    }

    fun sendNotificationReplyResponse(resp: NotificationReplyResponse) {
        sendAsync(newEnvelopeBuilder().setNotificationReplyResponse(resp).build())
    }

    fun sendFindPhoneStatus(ringing: Boolean) {
        sendAsync(
            newEnvelopeBuilder()
                .setFindPhoneStatus(FindPhoneStatus.newBuilder().setRinging(ringing))
                .build()
        )
    }

    fun sendPhoneTelemetryNow() {
        val tel = PhoneTelemetryCollector.collect(context)
        sendAsync(newEnvelopeBuilder().setPhoneTelemetry(tel).build())
    }

    fun sendFileCancel(transferId: String, reason: String = "Cancelled by user") {
        sendAsync(
            newEnvelopeBuilder()
                .setFileCancel(
                    FileCancel.newBuilder().setTransferId(transferId).setReason(reason)
                )
                .build()
        )
    }

    private fun sendAsync(env: Envelope) {
        scope.launch(Dispatchers.IO) {
            runCatching { sendEnvelope(env) }
        }
    }

    private suspend fun sendEnvelope(env: Envelope) {
        writeMutex.withLock {
            val out = activeOut ?: throw IllegalStateException("Not connected")
            ProtoFraming.writeFrame(out, env)
        }
    }

    private fun newEnvelopeBuilder(): Envelope.Builder =
        Envelope.newBuilder()
            .setId(nextId.getAndIncrement())
            .setTimestampMs(System.currentTimeMillis())

    private fun closeSocketQuietly() {
        activeOut = null
        runCatching { activeSocket?.close() }
        activeSocket = null
    }

    companion object {
        private const val TAG = "ControlClientManager"
        private const val QUICK_RETRY_SAME_PC_MS = 3_000L
        private const val FAILOVER_WINDOW_MS = 30_000L
        private const val MAX_LOW_POWER_BACKOFF_MS = 60_000L
    }
}
