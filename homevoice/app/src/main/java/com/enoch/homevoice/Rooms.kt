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
import kotlin.math.round

/**
 * A Home Assistant room recognized by its compact Wi-Fi signal stats ([bands]:
 * rolling mean and spread in dBm per access point band across [scans] scans).
 */
data class Room(
    val name: String,
    val bands: Map<String, BandStats> = emptyMap(),
    val scans: Int = 0,
) {
    val isMapped: Boolean get() = bands.isNotEmpty() && scans > 0
}

/**
 * Where the phone thinks it is, the closest candidate when no room matched
 * within strict tolerance, and the scan details so the user can confirm or
 * pick another room to save the scan.
 */
data class RoomGuess(
    val room: String?,
    val how: String,
    val closest: WifiMap.Score? = null,
    val detail: String = "",
    val scores: List<WifiMap.Score> = emptyList(),
    val reading: Reading = emptyMap(),
    val fresh: Boolean = false,
    val ageMs: Long = Long.MAX_VALUE,
    val trustedNetwork: Boolean = false,
)

/**
 * Rooms are kept as compact JSON in the app's preferences: one [BandStats] per
 * access point band per room. Legacy `samples` arrays are migrated automatically
 * on load.
 */
class RoomStore(context: Context) {
    private val prefs = context.getSharedPreferences("homevoice", Context.MODE_PRIVATE)

    fun load(): List<Room> = runCatching {
        val a = JSONArray(prefs.getString("rooms", "[]"))
        List(a.length()) { i ->
            val o = a.getJSONObject(i)
            val name = o.getString("name")
            val bandsObj = o.optJSONObject("bands")
            if (bandsObj != null) {
                val bands = bandsObj.keys().asSequence().associateWith { k ->
                    val b = bandsObj.getJSONObject(k)
                    BandStats(
                        mean = b.getDouble("mean"),
                        spread = b.optDouble("spread", BandStats.DEFAULT_SPREAD),
                        seen = b.optInt("seen", 1),
                    )
                }
                val scans = o.optInt("scans", bands.values.maxOfOrNull { it.seen } ?: 0)
                Room(name = name, bands = bands, scans = if (bands.isEmpty()) 0 else scans.coerceAtLeast(1))
            } else {
                // Migrate legacy raw scan lists into compact rolling stats.
                val legacySamples = o.optJSONArray("samples")?.let { s ->
                    List(s.length()) { j ->
                        val r = s.getJSONObject(j)
                        r.keys().asSequence().associateWith { r.getInt(it) }
                    }
                }.orEmpty()
                WifiMap.mergeAll(Room(name), legacySamples)
            }
        }
    }.getOrDefault(emptyList())

    fun save(rooms: List<Room>) {
        val a = JSONArray()
        rooms.forEach { r ->
            a.put(JSONObject().apply {
                put("name", r.name)
                if (r.isMapped) {
                    put("scans", r.scans)
                    put("bands", JSONObject().apply {
                        r.bands.forEach { (id, b) ->
                            put(id, JSONObject().apply {
                                put("mean", round(b.mean * 10.0) / 10.0)
                                put("spread", round(b.spread * 10.0) / 10.0)
                                put("seen", b.seen)
                            })
                        }
                    })
                }
            })
        }
        prefs.edit().putString("rooms", a.toString()).apply()
    }
}

/**
 * Recognizes the current room by comparing a Wi-Fi scan against each room's
 * rolling signal stats. Needs location permission (Android hides Wi-Fi scan
 * results and SSID without it). Nothing here uses the network.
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

    /** Read-only Wi-Fi scan and room match (with closest candidate when unsure). */
    suspend fun detect(rooms: List<Room>, fresh: Boolean = false): RoomGuess {
        if (rooms.isEmpty() && !fresh) return RoomGuess(null, "no rooms set up")
        if (!hasPermission()) return RoomGuess(null, "location permission needed")

        val ssid = currentSsid()
        val known = rooms.flatMap { it.bands.keys }.toSet()
        if (ssid == null && known.isEmpty()) {
            return RoomGuess(null, if (rooms.isEmpty()) "no rooms set up" else "not on Wi-Fi")
        }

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
        if (rooms.none { it.isMapped }) {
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
        return RoomGuess(
            room = m.room,
            how = m.how + ageSuffix,
            closest = m.closest,
            detail = detail,
            scores = m.scores,
            reading = scan.reading,
            fresh = scan.fresh,
            ageMs = scan.ageMs,
            trustedNetwork = trusted,
        )
    }

    companion object {
        /** Older scan results than this (when Android throttles scans) aren't trusted. */
        const val MAX_SCAN_AGE_MS = 60_000L
    }
}
