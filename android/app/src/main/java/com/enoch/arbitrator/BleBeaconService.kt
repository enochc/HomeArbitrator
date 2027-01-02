package com.enoch.arbitrator

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.le.AdvertiseCallback
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertiseSettings
import android.bluetooth.le.BluetoothLeAdvertiser
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.location.LocationManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.provider.Settings
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.Executors

/**
 * Per-phone BLE beacon identity and service controller.
 *
 * Every install advertises the shared [HOMEVOICE_UUID] (kept from the old
 * HomeVoice app, so the scanners need no change) with its own
 * `(major, minor)` pair, fixed per phone (see [majorMinor]), so the room scanners recognize every family member's
 * phone with no setup on the scanners.
 */
object BleBeacon {
    const val APPLE_COMPANY_ID = 0x004C

    /** `484f4d45-564f-4943-4500-000000000001` ("HOMEVOICE" + version 1). */
    val HOMEVOICE_UUID_BYTES = byteArrayOf(
        0x48, 0x4F, 0x4D, 0x45,
        0x56, 0x4F,
        0x49, 0x43,
        0x45, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    )

    /** Live human-readable status, shown in Settings. */
    @Volatile
    var statusText = "Off"
        internal set

    fun hasPermission(context: Context): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_ADVERTISE) == PackageManager.PERMISSION_GRANTED
        } else {
            true
        }

    fun hasFineLocation(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED

    /** Android 10+ hides the Wi-Fi SSID in the background without background location. */
    fun hasBackgroundLocation(context: Context): Boolean =
        hasFineLocation(context) && (
            Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.ACCESS_BACKGROUND_LOCATION) == PackageManager.PERMISSION_GRANTED
            )

    /**
     * Stable `(major, minor)` pair for this phone, derived from Android's
     * per-device ID (Settings.Secure.ANDROID_ID). That ID survives reinstalls
     * and app data wipes; it changes only on a factory reset or if the app is
     * signed with a different key. Falls back to a random pair, kept in
     * prefs, if the device gives no usable ID.
     */
    fun majorMinor(context: Context): Pair<Int, Int> =
        fromDeviceId(context) ?: randomPair(context)

    @SuppressLint("HardwareIds")
    private fun fromDeviceId(context: Context): Pair<Int, Int>? {
        val androidId = Settings.Secure.getString(context.contentResolver, Settings.Secure.ANDROID_ID)
        // 9774d56d682e549c is the one ID a batch of old phones all shared.
        if (androidId.isNullOrBlank() || androidId == "9774d56d682e549c") return null
        val digest = MessageDigest.getInstance("SHA-256")
            .digest("arbitrator-beacon:$androidId".toByteArray(Charsets.UTF_8))
        // Walk the hash two bytes at a time; 0 is not a valid major or minor.
        val words = (0 until digest.size / 2)
            .map { ((digest[2 * it].toInt() and 0xFF) shl 8) or (digest[2 * it + 1].toInt() and 0xFF) }
            .filter { it != 0 }
        if (words.size < 2) return null
        return words[0] to words[1]
    }

    private fun randomPair(context: Context): Pair<Int, Int> {
        val prefs = context.getSharedPreferences("beacon", Context.MODE_PRIVATE)
        var major = prefs.getInt("beacon_major", 0)
        var minor = prefs.getInt("beacon_minor", 0)
        if (major !in 1..0xFFFF || minor !in 1..0xFFFF) {
            val rnd = SecureRandom()
            major = rnd.nextInt(0xFFFE) + 1
            minor = rnd.nextInt(0xFFFE) + 1
            prefs.edit().putInt("beacon_major", major).putInt("beacon_minor", minor).apply()
        }
        return major to minor
    }

    /** Canonical `"major-minor"` hex ID sent to the server (e.g. `"7a3f-19b2"`). */
    fun id(context: Context): String {
        val (major, minor) = majorMinor(context)
        return "%04x-%04x".format(major, minor)
    }

    fun buildPayload(major: Int, minor: Int): ByteArray {
        val out = ByteArray(23)
        out[0] = 0x02
        out[1] = 0x15
        System.arraycopy(HOMEVOICE_UUID_BYTES, 0, out, 2, 16)
        out[18] = ((major ushr 8) and 0xFF).toByte()
        out[19] = (major and 0xFF).toByte()
        out[20] = ((minor ushr 8) and 0xFF).toByte()
        out[21] = (minor and 0xFF).toByte()
        out[22] = (-59).toByte() // calibrated 1m RSSI
        return out
    }

    private val registerExecutor = Executors.newSingleThreadExecutor()

    /**
     * Tell the server this phone's beacon belongs to the person named in
     * Settings, so the scanners' sightings carry a name. Runs in order off the
     * main thread; does nothing without a name or a login.
     */
    fun register(context: Context) {
        val app = context.applicationContext
        registerExecutor.execute {
            val name = AppSettings.load(app).personName
            val api = PresenceApi.from(app)
            if (name.isEmpty() || api == null) return@execute
            runCatching { api.register(id(app), name) }
                .onFailure { AppLog.warn(app, "ArbitratorBLE", "beacon register failed: ${it.message}") }
        }
    }

    /**
     * The beacon was turned off, not out of range: tell the server once, so it
     * stops counting this phone in the last room it was heard in. Without a
     * connection it is tried again a few times, then when the app next opens.
     */
    fun reportOff(context: Context) {
        val app = context.applicationContext
        val prefs = app.getSharedPreferences("beacon", Context.MODE_PRIVATE)
        if (!prefs.getBoolean(HEARD, false)) return
        prefs.edit().putBoolean(HEARD, false).apply()
        offExecutor.execute {
            for (wait in longArrayOf(0, 5_000, 30_000)) {
                Thread.sleep(wait)
                // On again meanwhile: nothing to report.
                if (prefs.getBoolean(HEARD, false)) return@execute
                val sent = runCatching { PresenceApi.from(app)?.off(id(app)) }
                    .onFailure { AppLog.warn(app, "ArbitratorBLE", "beacon off report failed: ${it.message}") }
                if (sent.isSuccess) return@execute
            }
            prefs.edit().putBoolean(HEARD, true).apply()
        }
    }

    /** The beacon is on the air, so turning it off is worth a report. */
    internal fun broadcasting(context: Context) {
        context.getSharedPreferences("beacon", Context.MODE_PRIVATE).edit().putBoolean(HEARD, true).apply()
    }

    private const val HEARD = "on_air"
    private val offExecutor = Executors.newSingleThreadExecutor()

    /** Start, refresh, or stop the foreground advertiser to match saved settings and permissions. */
    fun sync(context: Context) {
        val app = context.applicationContext
        val enabled = AppSettings.load(app).bleBeacon
        if (!enabled) {
            app.stopService(Intent(app, BleBeaconService::class.java))
            statusText = "Off"
            reportOff(app)
            return
        }
        if (!hasPermission(app)) {
            app.stopService(Intent(app, BleBeaconService::class.java))
            reportOff(app)
            statusText = "Needs Nearby devices permission"
            return
        }
        val intent = Intent(app, BleBeaconService::class.java)
        runCatching { ContextCompat.startForegroundService(app, intent) }
            .onFailure { statusText = "Couldn't start beacon (${it.javaClass.simpleName})" }
    }
}

/**
 * Silent foreground service that broadcasts this phone's room beacon
 * while connected to the configured Home Wi-Fi SSID (or any Wi-Fi if left
 * blank), pausing automatically whenever on another network or away.
 */
class BleBeaconService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private var destroyed = false
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var advertiser: BluetoothLeAdvertiser? = null
    private var advertising = false
    /** startAdvertising was called and its callback hasn't answered yet. */
    private var starting = false
    /** Advertise mode the current broadcast was started with. */
    private var advertisingMode = AdvertiseSettings.ADVERTISE_MODE_LOW_POWER
    private var walking = false
    /** Still for [SETTLED_AFTER_MS] without a break. */
    private var settled = false
    private val settle = Runnable {
        settled = true
        matchMode()
    }
    private var wasOnHomeWifi = false
    private var awayJob: Job? = null
    private val wifi = WifiNetworks<Network>()
    private var wifiCallback: ConnectivityManager.NetworkCallback? = null
    private val dropGuess = Runnable { if (wifi.dropGuess()) updateAdvertising() }
    private var btReceiverRegistered = false
    private val motion by lazy { MotionWatcher(this, scope, ::onWalking) }
    private val rooms by lazy { RoomWatcher(this, scope) }

    private val advertiseCallback = object : AdvertiseCallback() {
        override fun onStartSuccess(settingsInEffect: AdvertiseSettings?) {
            if (destroyed || !starting) {
                runCatching { getSystemService(BluetoothManager::class.java)?.adapter?.bluetoothLeAdvertiser?.stopAdvertising(this) }
                return
            }
            advertising = true
            starting = false
            BleBeacon.broadcasting(this@BleBeaconService)
            motion.start()
            Log.i(TAG, "broadcasting ${BleBeacon.id(this@BleBeaconService)} (mode $advertisingMode)")
            val ssidNote = currentSsid()?.let { " on $it" }.orEmpty()
            BleBeacon.statusText = "Broadcasting$ssidNote (${BleBeacon.id(this@BleBeaconService)})"
            // Walking started or stopped while this one was starting.
            matchMode()
        }

        override fun onStartFailure(errorCode: Int) {
            if (destroyed || !starting) return
            starting = false
            if (errorCode == AdvertiseCallback.ADVERTISE_FAILED_ALREADY_STARTED) {
                advertising = true
                BleBeacon.broadcasting(this@BleBeaconService)
                motion.start()
                return
            }
            advertising = false
            AppLog.warn(this@BleBeaconService, TAG, "advertise failed: $errorCode")
            BleBeacon.statusText = "BLE advertise error ($errorCode)"
        }
    }

    private val btReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                BluetoothAdapter.ACTION_STATE_CHANGED -> updateAdvertising()
                // Location went off or on: Android forgot the circle around home.
                LocationManager.PROVIDERS_CHANGED_ACTION -> HomeWatch.sync(context, again = true)
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ContextCompat.registerReceiver(
            this,
            btReceiver,
            IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED).apply { addAction(LocationManager.PROVIDERS_CHANGED_ACTION) },
            // ACTION_STATE_CHANGED is sent by com.android.bluetooth (UID 1002), not system_server.
            ContextCompat.RECEIVER_EXPORTED,
        )
        btReceiverRegistered = true
        main.postDelayed(settle, SETTLED_AFTER_MS)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!BleBeacon.hasPermission(this)) {
            BleBeacon.statusText = "Needs Nearby devices permission"
            stopSelf()
            return START_NOT_STICKY
        }
        val fgType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
        } else {
            0
        }
        runCatching {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, buildNotification(), fgType)
        }.onFailure {
            BleBeacon.statusText = "Foreground start blocked"
            stopSelf()
            return START_NOT_STICKY
        }
        // Settings may have changed how often to broadcast, or turned on room notifications.
        matchMode()
        rooms.sync()
        // Re-register callback if permissions changed so Android 12+ delivers WifiInfo SSID.
        registerWifiWatch()
        // Physical activity permission may have just been granted.
        if (advertising) motion.restart()
        updateAdvertising()
        return START_STICKY
    }

    override fun onDestroy() {
        destroyed = true
        main.removeCallbacksAndMessages(null)
        awayJob?.cancel()
        scope.cancel()
        stopAdvertising()
        rooms.stop()
        unregisterWifiWatch()
        if (btReceiverRegistered) {
            runCatching { unregisterReceiver(btReceiver) }
            btReceiverRegistered = false
        }
        super.onDestroy()
    }

    private fun unregisterWifiWatch() {
        val cm = getSystemService(ConnectivityManager::class.java)
        wifiCallback?.let { runCatching { cm.unregisterNetworkCallback(it) } }
        wifiCallback = null
    }

    private fun registerWifiWatch() {
        unregisterWifiWatch()
        val cm = getSystemService(ConnectivityManager::class.java)
        // Until the callback has answered, what Android calls active will do.
        val active = cm.activeNetwork
        val caps = active?.let { cm.getNetworkCapabilities(it) }
        wifi.restart()
        if (active != null && caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true) {
            wifi.guess(active, ssidOf(caps.transportInfo as? WifiInfo))
        }

        val cb = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && BleBeacon.hasFineLocation(this)) {
            object : ConnectivityManager.NetworkCallback(FLAG_INCLUDE_LOCATION_INFO) {
                override fun onAvailable(network: Network) = wifiSeen(this, network, null)
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) =
                    wifiSeen(this, network, ssidOf(caps.transportInfo as? WifiInfo))
                override fun onLost(network: Network) = wifiLost(this, network)
            }
        } else {
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = wifiSeen(this, network, null)
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) =
                    wifiSeen(this, network, ssidOf(caps.transportInfo as? WifiInfo))
                override fun onLost(network: Network) = wifiLost(this, network)
            }
        }
        val req = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        runCatching { cm.registerNetworkCallback(req, cb) }.onSuccess {
            wifiCallback = cb
            // The callback names every Wi-Fi there is right away. A guess it
            // didn't confirm was already gone, and no loss will be reported for it.
            main.removeCallbacks(dropGuess)
            main.postDelayed(dropGuess, GUESS_FOR_MS)
        }
    }

    private fun wifiSeen(from: ConnectivityManager.NetworkCallback, network: Network, ssid: String?) {
        main.post {
            if (destroyed || from !== wifiCallback) return@post
            wifi.seen(network, ssid)
            updateAdvertising()
        }
    }

    private fun wifiLost(from: ConnectivityManager.NetworkCallback, network: Network) {
        main.post {
            if (destroyed || from !== wifiCallback) return@post
            wifi.lost(network)
            updateAdvertising()
        }
    }

    private fun ssidOf(info: WifiInfo?): String? =
        info?.ssid?.removeSurrounding("\"")?.takeIf { it.isNotEmpty() && it != "<unknown ssid>" }

    @Suppress("DEPRECATION")
    private fun currentSsid(): String? {
        if (!BleBeacon.hasFineLocation(this)) return null
        wifi.ssid()?.let { return it }
        return ssidOf(applicationContext.getSystemService(WifiManager::class.java)?.connectionInfo)
    }

    /**
     * How often to broadcast. The scanners share their radio with Wi-Fi and
     * listen a quarter of the time, so at one a second (low power) they catch
     * a phone only every several seconds, and miss it for half a minute at a
     * time. That is enough once it has been still for a while. Before that it
     * may only have missed the steps, so it keeps to four a second (balanced);
     * while walking, ten a second (low latency) lets them hear every second. TX power is the
     * same in all of them, so signal strengths stay comparable. It is high, as
     * a scanner in the same room can otherwise hear the phone at -80 to -90 dBm,
     * where packets get lost. Changing it makes saved room marks out of date.
     */
    private fun wantMode(): Int = when {
        walking -> AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY
        !settled || AppSettings.load(this).bleFast -> AdvertiseSettings.ADVERTISE_MODE_BALANCED
        else -> AdvertiseSettings.ADVERTISE_MODE_LOW_POWER
    }

    private fun onWalking(now: Boolean) {
        walking = now
        settled = false
        main.removeCallbacks(settle)
        if (!now) main.postDelayed(settle, SETTLED_AFTER_MS)
        matchMode()
        rooms.walking(now)
    }

    /** Restart a running broadcast if it should be faster or slower. The motion watch keeps going. */
    @SuppressLint("MissingPermission")
    private fun matchMode() {
        if (!advertising || advertisingMode == wantMode()) return
        runCatching { advertiser?.stopAdvertising(advertiseCallback) }
        advertising = false
        startBroadcast()
        // Bluetooth just went off: nothing left to watch.
        if (!starting) motion.stop()
    }

    private fun configuredHomeSsids(): List<String> = AppSettings.load(this).homeSsids

    @SuppressLint("MissingPermission")
    private fun updateAdvertising() {
        if (!BleBeacon.hasPermission(this)) {
            stopAdvertising()
            BleBeacon.statusText = "Needs Nearby devices permission"
            return
        }
        if (!wifi.connected) {
            Log.i(TAG, "paused: not on Wi-Fi")
            stopAdvertising()
            scheduleAwayReportIfNeeded()
            BleBeacon.statusText = "Paused (not on Wi-Fi)"
            return
        }
        val wantedSsids = configuredHomeSsids()
        if (wantedSsids.isNotEmpty()) {
            val ssid = currentSsid()
            if (ssid == null && advertising) {
                // SSID briefly hidden (e.g. while the Wi-Fi callback re-registers): keep broadcasting.
                Log.i(TAG, "SSID not readable right now; still broadcasting")
                return
            }
            if (ssid == null) {
                Log.i(TAG, "paused: SSID not readable")
                stopAdvertising()
                BleBeacon.statusText = if (!BleBeacon.hasBackgroundLocation(this)) {
                    "Paused (allow Location 'All the time' to check Wi-Fi SSID)"
                } else {
                    "Paused (Wi-Fi name unavailable: check that phone Location is on)"
                }
                return
            }
            if (wantedSsids.none { it.equals(ssid, ignoreCase = true) }) {
                Log.i(TAG, "paused: on '$ssid', not home Wi-Fi")
                stopAdvertising()
                scheduleAwayReportIfNeeded()
                BleBeacon.statusText = "Paused (on '$ssid', not home Wi-Fi)"
                return
            }
        }
        // Back on a configured home network; HomeWatch.moved deduplicates HOME == true.
        if (wantedSsids.isNotEmpty()) HomeWatch.moved(this, true)
        // Back on home Wi-Fi: cancel any pending away notification.
        wasOnHomeWifi = true
        awayJob?.cancel()
        awayJob = null
        val adapter = getSystemService(BluetoothManager::class.java)?.adapter
        if (adapter == null || !adapter.isEnabled) {
            stopAdvertising()
            BleBeacon.reportOff(this)
            BleBeacon.statusText = "Paused (Bluetooth is off)"
            return
        }
        if (starting) return
        if (advertising) {
            val ssidNote = currentSsid()?.let { " on $it" }.orEmpty()
            BleBeacon.statusText = "Broadcasting$ssidNote (${BleBeacon.id(this)})"
            return
        }
        startBroadcast()
    }

    @SuppressLint("MissingPermission")
    private fun startBroadcast() {
        val adv = getSystemService(BluetoothManager::class.java)?.adapter?.bluetoothLeAdvertiser
        if (adv == null) {
            BleBeacon.statusText = "Phone doesn't support BLE advertising"
            return
        }
        val (major, minor) = BleBeacon.majorMinor(this)
        advertisingMode = wantMode()
        val settings = AdvertiseSettings.Builder()
            .setAdvertiseMode(advertisingMode)
            .setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_HIGH)
            .setConnectable(false)
            .setTimeout(0)
            .build()
        val data = AdvertiseData.Builder()
            .setIncludeDeviceName(false)
            .setIncludeTxPowerLevel(false)
            .addManufacturerData(BleBeacon.APPLE_COMPANY_ID, BleBeacon.buildPayload(major, minor))
            .build()
        advertiser = adv
        starting = true
        runCatching { adv.startAdvertising(settings, data, advertiseCallback) }
            .onFailure {
                starting = false
                BleBeacon.statusText = "BLE error: ${it.message}"
            }
    }

    /**
     * When the phone leaves home Wi-Fi continuously for 90s (ignoring brief
     * mesh handoffs), tell the server this phone is now away. Mobile data can be
     * missing just then, so it is tried a few times. Coming home cancels it.
     */
    private fun scheduleAwayReportIfNeeded() {
        if (!wasOnHomeWifi || awayJob?.isActive == true) return
        awayJob = scope.launch(Dispatchers.Main) {
            delay(90_000L)
            for (wait in AWAY_RETRIES_MS) {
                delay(wait)
                if (destroyed) return@launch
                val sent = withContext(Dispatchers.IO) {
                    runCatching { PresenceApi.from(this@BleBeaconService)?.away(BleBeacon.id(this@BleBeaconService)) }
                        .onFailure { AppLog.warn(this@BleBeaconService, TAG, "away report failed: ${it.message}") }
                        .isSuccess
                }
                if (sent) break
            }
            wasOnHomeWifi = false
        }
    }

    @SuppressLint("MissingPermission")
    private fun stopAdvertising() {
        if (advertising || starting) {
            runCatching { advertiser?.stopAdvertising(advertiseCallback) }
        }
        if (advertising) motion.stop()
        advertising = false
        starting = false
    }

    private fun buildNotification(): Notification {
        val nm = getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            val ch = NotificationChannel(CHANNEL_ID, "Room presence", NotificationManager.IMPORTANCE_MIN).apply {
                description = "Broadcasts low-power room presence beacon while on home Wi-Fi"
                setShowBadge(false)
            }
            nm.createNotificationChannel(ch)
        }
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_status)
            .setContentTitle("Room presence")
            .setContentText("Active while connected to home Wi-Fi")
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setContentIntent(openIntent)
            .build()
    }

    companion object {
        private const val CHANNEL_ID = "presence"
        private const val NOTIFICATION_ID = 4201
        private const val TAG = "ArbitratorBLE"
        /** The server believes "still" after as long (STILL_SURE). */
        private const val SETTLED_AFTER_MS = 5 * 60_000L
        /** How long to go by the active network before the callback has answered. */
        private const val GUESS_FOR_MS = 5_000L
        /** Waits before each try to say the phone left. */
        private val AWAY_RETRIES_MS = longArrayOf(0, 15_000, 60_000, 5 * 60_000, 15 * 60_000)
    }
}

/** Restarts what is turned on after a phone reboot or an app update. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            BleBeacon.sync(context)
            HomeWatch.sync(context, again = true)
        }
    }
}
