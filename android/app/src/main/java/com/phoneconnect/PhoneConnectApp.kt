package com.phoneconnect

import android.app.Application
import com.phoneconnect.data.AppPreferences
import com.phoneconnect.network.ControlClientManager
import com.phoneconnect.network.FileTransferClient
import com.phoneconnect.network.LanDiscovery
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob

class PhoneConnectApp : Application() {
    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    lateinit var prefs: AppPreferences
        private set
    lateinit var controlClient: ControlClientManager
        private set
    lateinit var fileTransfer: FileTransferClient
        private set
    lateinit var lanDiscovery: LanDiscovery
        private set

    override fun onCreate() {
        super.onCreate()
        prefs = AppPreferences(this)
        controlClient = ControlClientManager(this, prefs, appScope)
        fileTransfer = FileTransferClient(this, controlClient, appScope)
        lanDiscovery = LanDiscovery(this, prefs.deviceId, appScope)
        controlClient.attachDiscovery(lanDiscovery)
    }
}
