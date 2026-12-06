package com.enoch.homevoice

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import androidx.core.content.ContextCompat
import org.json.JSONArray
import org.json.JSONObject

/**
 * A Home Assistant room the phone can recognize by its Wi-Fi signal fingerprint
 * ([samples]: signal strength per access point band).
 */
data class Room(
    val name: String,
    val samples: List<Reading> = emptyList(),
)

/**
 * Where the phone thinks it is, how it decided, and the scan details so the
 * Room Check dialog can show distances and learn when corrected.
 */
data class RoomGuess(
    val room: String?,
    val how: String,
    val detail: String = "",
    val scores: List<WifiMap.Score> = emptyList(),
    val reading: Reading = emptyMap(),
    val fresh: Boolean = false,
    val ageMs: Long = Long.MAX_VALUE,
    val trustedNetwork: Boolean = false,
)

/** Rooms are kept as JSON in the app's preferences. */
class RoomStore(context: Context) {
    private val prefs = context.getSharedPreferences("homevoice", Context.MODE_PRIVATE)

    fun load(): List<Room> = runCatching {
        val a = JSONArray(prefs.getString("rooms", "[]"))
        List(a.length()) { i ->
            val o = a.getJSONObject(i)
            Room(
                name = o.getString("name"),
                samples = o.optJSONArray("samples")?.let { s ->
                    List(s.length()) { j ->
                        val r = s.getJSONObject(j)
                        r.keys().asSequence().associateWith { r.getInt(it) }
                    }
                }.orEmpty(),
            )
        }
    }.getOrDefault(emptyList())

    fun save(rooms: List<Room>) {
        val a = JSONArray()
        rooms.forEach { r ->
            a.put(JSONObject().apply {
                put("name", r.name)
                if (r.samples.isNotEmpty()) put("samples", JSONArray(r.samples.map { JSONObject(it) }))
            })
        }
        prefs.edit().putString("rooms", a.toString()).apply()
    }
}

/**
 * Recognizes the current room by comparing a Wi-Fi scan against each room's
 * saved signal fingerprint. Needs location permission (Android hides Wi-Fi
 * scan results and SSID without it). Nothing here uses the network.
 */
class RoomLocator(private val context: Context) {
    val scanner = WifiScanner(context)

    private val wifi = context.applicationContext.getSystemService(WifiManager::class.java)
    private val connectivity = context.applicationContext.getSystemService(ConnectivityManager::class.java)

    @Volatile private var lastWifi: WifiInfo? = null
    private var callback: ConnectivityManager.NetworkCallback? = null

    fun hasPermission(): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED

    /**
     * On Android 12+ the home Wi-Fi's SSID only comes through a network
     * callback that asks for location info, so keep one registered.
     */
    fun start() {
        if (callback != null || !hasPermission() || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val cb = object : ConnectivityManager.NetworkCallback(FLAG_INCLUDE_LOCATION_INFO) {
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                (caps.transportInfo as? WifiInfo)?.let { lastWifi = it }
            }
            override fun onLost(network: Network) {
                lastWifi = null
            }
        }
        val request = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        runCatching { connectivity.registerNetworkCallback(request, cb) }.onSuccess { callback = cb }
    }

    fun stop() {
        callback?.let { runCatching { connectivity.unregisterNetworkCallback(it) } }
        callback = null
    }

    /** The home Wi-Fi's name as scan results spell it, or null when not on Wi-Fi. */
    @Suppress("DEPRECATION")
    fun currentSsid(): String? {
        if (!hasPermission()) return null
        val ssid = (lastWifi ?: wifi.connectionInfo)?.ssid ?: return null
        return ssid.removeSurrounding("\"").takeIf { it.isNotEmpty() && it != "<unknown ssid>" }
    }

    /** Scan Wi-Fi and match against [rooms]. */
    suspend fun detect(rooms: List<Room>, fresh: Boolean = false): RoomGuess {
        if (rooms.isEmpty() && !fresh) return RoomGuess(null, "no rooms set up")
        if (!hasPermission()) return RoomGuess(null, "location permission needed")

        val ssid = currentSsid()
        val known = rooms.flatMap { r -> r.samples.flatMap { it.keys } }.toSet()
        if (ssid == null && known.isEmpty()) {
            return RoomGuess(null, if (rooms.isEmpty()) "no rooms set up" else "not on Wi-Fi")
        }

        // Scan the home Wi-Fi SSID (plus any previously mapped BSSIDs) so strong
        // unmapped home mesh nodes are seen too, while neighbor routers are ignored.
        val scan = scanner.scan(
            ssid = ssid,
            only = if (ssid == null) known else null,
            alsoInclude = known,
            waitMs = 4_000,
            reuseMs = if (fresh) 0 else 10_000,
        )
        val trusted = ssid != null
        if (rooms.isEmpty()) {
            return RoomGuess(
                room = null,
                how = "no rooms set up",
                reading = scan.reading,
                fresh = scan.fresh,
                ageMs = scan.ageMs,
                trustedNetwork = trusted,
            )
        }
        if (rooms.none { it.samples.isNotEmpty() }) {
            return RoomGuess(
                room = null,
                how = "no rooms mapped yet",
                reading = scan.reading,
                fresh = scan.fresh,
                ageMs = scan.ageMs,
                trustedNetwork = trusted,
            )
        }
        if (scan.reading.isEmpty() || scan.ageMs > MAX_SCAN_AGE_MS) {
            val why = if (ssid == null) "not on Wi-Fi" else "no recent Wi-Fi scan"
            return RoomGuess(
                room = null,
                how = why,
                reading = scan.reading,
                fresh = scan.fresh,
                ageMs = scan.ageMs,
                trustedNetwork = trusted,
            )
        }

        val m = WifiMap.match(rooms, scan.reading, trustedNetwork = trusted)
        val detail = WifiMap.describe(m.scores)
        val ageSuffix = if (scan.fresh) "" else ", ${scan.ageMs / 1000}s old scan"
        return if (m.room != null) {
            RoomGuess(
                room = m.room,
                how = m.how + ageSuffix,
                detail = detail,
                scores = m.scores,
                reading = scan.reading,
                fresh = scan.fresh,
                ageMs = scan.ageMs,
                trustedNetwork = trusted,
            )
        } else {
            RoomGuess(
                room = null,
                how = m.how + ageSuffix,
                detail = detail,
                scores = m.scores,
                reading = scan.reading,
                fresh = scan.fresh,
                ageMs = scan.ageMs,
                trustedNetwork = trusted,
            )
        }
    }

    companion object {
        /** Older scan results than this (when Android throttles scans) aren't trusted. */
        const val MAX_SCAN_AGE_MS = 60_000L
    }
}
