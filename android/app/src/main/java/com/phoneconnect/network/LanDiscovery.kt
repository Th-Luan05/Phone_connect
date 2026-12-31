package com.phoneconnect.network

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.util.Log
import com.phoneconnect.data.DiscoveredPc
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress

class LanDiscovery(
    private val context: Context,
    private val localDeviceId: String,
    private val scope: CoroutineScope,
) {
    private val _discovered = MutableStateFlow<List<DiscoveredPc>>(emptyList())
    val discovered: StateFlow<List<DiscoveredPc>> = _discovered.asStateFlow()

    private val peersMap = LinkedHashMap<String, DiscoveredPc>()
    private val json = Json { ignoreUnknownKeys = true }

    data class ConnectSignalEvent(
        val pc: DiscoveredPc,
        val forceSwitch: Boolean,
    )

    private var nsdManager: NsdManager? = null
    private var nsdListener: NsdManager.DiscoveryListener? = null
    private var udpJob: Job? = null
    private var signalJob: Job? = null
    @Volatile
    private var signalSocket: DatagramSocket? = null

    @Serializable
    private data class UdpProbe(
        val type: String = "probe",
        @SerialName("device_id") val deviceId: String,
        @SerialName("protocol_version") val protocolVersion: Int = 1,
    )

    @Serializable
    private data class UdpAnnounce(
        val type: String = "",
        @SerialName("device_id") val deviceId: String = "",
        @SerialName("device_name") val deviceName: String = "",
        val platform: String = "",
        @SerialName("control_port") val controlPort: Int = 45679,
        @SerialName("data_port") val dataPort: Int = 45680,
        @SerialName("cert_fingerprint_sha256") val certFingerprintSha256: String = "",
        @SerialName("force_switch") val forceSwitch: Boolean = false,
    )

    @Volatile
    var isRunning: Boolean = false
        private set

    fun start() {
        if (isRunning) return
        isRunning = true
        startNsd()
        startUdpScan()
    }

    fun refresh() {
        scope.launch(Dispatchers.IO) {
            sendUdpProbe()
        }
    }

    /**
     * Performs a lightweight one-shot UDP broadcast probe (listening briefly for replies)
     * without keeping an NSD listener or background loop alive. Ideal for battery-friendly
     * auto-failover & DHCP IP refresh when running in the background.
     */
    suspend fun probeOnce(timeoutMs: Long = 1200L): List<DiscoveredPc> =
        kotlinx.coroutines.withContext(Dispatchers.IO) {
            runCatching {
                DatagramSocket().use { socket ->
                    socket.broadcast = true
                    socket.soTimeout = timeoutMs.toInt().coerceAtLeast(300)

                    val probeBytes = json.encodeToString(UdpProbe(deviceId = localDeviceId)).toByteArray()
                    val broadcastAddr = InetAddress.getByName("255.255.255.255")
                    socket.send(DatagramPacket(probeBytes, probeBytes.size, broadcastAddr, UDP_DISCOVERY_PORT))

                    val deadline = System.currentTimeMillis() + timeoutMs
                    val buf = ByteArray(4096)
                    while (System.currentTimeMillis() < deadline) {
                        val remain = (deadline - System.currentTimeMillis()).toInt().coerceAtLeast(100)
                        socket.soTimeout = remain
                        val pkt = DatagramPacket(buf, buf.size)
                        try {
                            socket.receive(pkt)
                            val payload = String(pkt.data, 0, pkt.length, Charsets.UTF_8)
                            val ann = runCatching { json.decodeFromString<UdpAnnounce>(payload) }.getOrNull()
                            if (ann != null &&
                                (ann.type == "announce" || ann.type == "connect_signal") &&
                                ann.deviceId.isNotEmpty() &&
                                ann.deviceId != localDeviceId
                            ) {
                                recordPeer(
                                    DiscoveredPc(
                                        deviceId = ann.deviceId,
                                        deviceName = ann.deviceName.ifBlank { "Desktop" },
                                        platform = ann.platform,
                                        host = pkt.address.hostAddress ?: continue,
                                        controlPort = ann.controlPort,
                                        dataPort = ann.dataPort,
                                        certFingerprintSha256 = ann.certFingerprintSha256,
                                    )
                                )
                            }
                        } catch (_: java.net.SocketTimeoutException) {
                            break
                        }
                    }
                }
            }
            _discovered.value
        }

    /**
     * Passive zero-polling UDP listener bound on port 45678 waiting for PC-initiated
     * `connect_signal` (Broadcast or directed Unicast) or `announce` packets.
     */
    fun startSignalListener(onSignal: (ConnectSignalEvent) -> Unit) {
        if (signalJob?.isActive == true) return
        signalJob = scope.launch(Dispatchers.IO) {
            val buf = ByteArray(4096)
            while (isActive) {
                try {
                    val sock = DatagramSocket(null).apply {
                        reuseAddress = true
                        broadcast = true
                        bind(java.net.InetSocketAddress(UDP_DISCOVERY_PORT))
                    }
                    signalSocket = sock
                    sock.use { s ->
                        while (isActive) {
                            val pkt = DatagramPacket(buf, buf.size)
                            s.receive(pkt)
                            val payload = String(pkt.data, 0, pkt.length, Charsets.UTF_8)
                            val ann = runCatching { json.decodeFromString<UdpAnnounce>(payload) }.getOrNull()
                            if (ann != null &&
                                (ann.type == "connect_signal" || ann.type == "announce") &&
                                ann.deviceId.isNotEmpty() &&
                                ann.deviceId != localDeviceId
                            ) {
                                val host = pkt.address.hostAddress ?: continue
                                val pc = DiscoveredPc(
                                    deviceId = ann.deviceId,
                                    deviceName = ann.deviceName.ifBlank { "Desktop" },
                                    platform = ann.platform,
                                    host = host,
                                    controlPort = ann.controlPort,
                                    dataPort = ann.dataPort,
                                    certFingerprintSha256 = ann.certFingerprintSha256,
                                )
                                recordPeer(pc)
                                onSignal(ConnectSignalEvent(pc = pc, forceSwitch = ann.forceSwitch))
                            }
                        }
                    }
                } catch (e: Throwable) {
                    if (isActive) {
                        Log.w(TAG, "Passive signal listener interrupted: ${e.message}")
                        kotlinx.coroutines.delay(5_000L)
                    }
                } finally {
                    signalSocket = null
                }
            }
        }
    }

    fun stopSignalListener() {
        signalJob?.cancel()
        signalJob = null
        runCatching { signalSocket?.close() }
        signalSocket = null
    }

    fun stop() {
        isRunning = false
        udpJob?.cancel()
        udpJob = null
        val mgr = nsdManager
        val listener = nsdListener
        if (mgr != null && listener != null) {
            runCatching { mgr.stopServiceDiscovery(listener) }
        }
        nsdListener = null
    }

    private fun startNsd() {
        val mgr = context.getSystemService(Context.NSD_SERVICE) as? NsdManager ?: return
        nsdManager = mgr

        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {}
            override fun onServiceFound(service: NsdServiceInfo) {
                @Suppress("DEPRECATION")
                mgr.resolveService(service, object : NsdManager.ResolveListener {
                    override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {}
                    override fun onServiceResolved(info: NsdServiceInfo) {
                        val attrs = info.attributes
                        val id = attrs["device_id"]?.decodeToString() ?: return
                        if (id == localDeviceId) return
                        @Suppress("DEPRECATION")
                        val host = info.host?.hostAddress ?: return
                        val pc = DiscoveredPc(
                            deviceId = id,
                            deviceName = attrs["device_name"]?.decodeToString() ?: info.serviceName,
                            platform = attrs["platform"]?.decodeToString() ?: "desktop",
                            host = host,
                            controlPort = info.port,
                            dataPort = attrs["data_port"]?.decodeToString()?.toIntOrNull() ?: 45680,
                            certFingerprintSha256 = attrs["cert_fp"]?.decodeToString() ?: "",
                        )
                        recordPeer(pc)
                    }
                })
            }

            override fun onServiceLost(service: NsdServiceInfo) {}
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(TAG, "NSD start failed: $errorCode")
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }

        nsdListener = listener
        runCatching {
            mgr.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }
    }

    private fun startUdpScan() {
        udpJob = scope.launch(Dispatchers.IO) {
            runCatching {
                DatagramSocket().use { socket ->
                    socket.broadcast = true
                    socket.soTimeout = 3000

                    val probeBytes = json.encodeToString(UdpProbe(deviceId = localDeviceId)).toByteArray()
                    val broadcastAddr = InetAddress.getByName("255.255.255.255")
                    socket.send(DatagramPacket(probeBytes, probeBytes.size, broadcastAddr, UDP_DISCOVERY_PORT))

                    val buf = ByteArray(4096)
                    while (isActive) {
                        val pkt = DatagramPacket(buf, buf.size)
                        try {
                            socket.receive(pkt)
                            val payload = String(pkt.data, 0, pkt.length, Charsets.UTF_8)
                            val ann = runCatching { json.decodeFromString<UdpAnnounce>(payload) }.getOrNull()
                            if (ann != null &&
                                (ann.type == "announce" || ann.type == "connect_signal") &&
                                ann.deviceId.isNotEmpty() &&
                                ann.deviceId != localDeviceId
                            ) {
                                recordPeer(
                                    DiscoveredPc(
                                        deviceId = ann.deviceId,
                                        deviceName = ann.deviceName.ifBlank { "Desktop" },
                                        platform = ann.platform,
                                        host = pkt.address.hostAddress ?: continue,
                                        controlPort = ann.controlPort,
                                        dataPort = ann.dataPort,
                                        certFingerprintSha256 = ann.certFingerprintSha256,
                                    )
                                )
                            }
                        } catch (_: java.net.SocketTimeoutException) {
                            // Periodic probe every 3s while active
                            socket.send(DatagramPacket(probeBytes, probeBytes.size, broadcastAddr, UDP_DISCOVERY_PORT))
                        }
                    }
                }
            }.onFailure {
                Log.w(TAG, "UDP discovery error: ${it.message}")
            }
        }
    }

    private fun sendUdpProbe() {
        runCatching {
            DatagramSocket().use { sock ->
                sock.broadcast = true
                val bytes = json.encodeToString(UdpProbe(deviceId = localDeviceId)).toByteArray()
                val addr = InetAddress.getByName("255.255.255.255")
                sock.send(DatagramPacket(bytes, bytes.size, addr, UDP_DISCOVERY_PORT))
            }
        }
    }

    @Synchronized
    private fun recordPeer(pc: DiscoveredPc) {
        peersMap[pc.deviceId] = pc
        _discovered.value = peersMap.values.toList()
    }

    companion object {
        private const val TAG = "LanDiscovery"
        private const val SERVICE_TYPE = "_phoneconnect._tcp."
        private const val UDP_DISCOVERY_PORT = 45678
    }
}
