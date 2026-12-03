package com.enoch.homevoice

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.CancellationSignal
import android.os.SystemClock
import androidx.core.content.ContextCompat
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import kotlin.coroutines.resume

/**
 * A room the phone can recognize. [samples] is its Wi-Fi map: readings taken
 * while walking around it (see WifiMap). [nodes] are Wi-Fi access point
 * addresses the phone connects to in it; [lat]/[lon] are an optional GPS
 * point. Detection tries them in that order.
 */
data class Room(
    val name: String,
    val nodes: Set<String> = emptySet(),
    val lat: Double? = null,
    val lon: Double? = null,
    /** How close (meters) a GPS fix must be to count as this room. */
    val radius: Double = DEFAULT_RADIUS,
    val samples: List<Reading> = emptyList(),
) {
    companion object {
        const val DEFAULT_RADIUS = 5.0
    }
}

/** Where the phone thinks it is, how it decided, and the Wi-Fi map scores if it checked them. */
data class RoomGuess(val room: String?, val how: String, val detail: String = "")

/** Rooms are kept as JSON in the app's preferences. */
class RoomStore(context: Context) {
    private val prefs = context.getSharedPreferences("homevoice", Context.MODE_PRIVATE)

    fun load(): List<Room> = runCatching {
        val a = JSONArray(prefs.getString("rooms", "[]"))
        List(a.length()) { i ->
            val o = a.getJSONObject(i)
            val n = o.optJSONArray("nodes") ?: JSONArray()
            Room(
                name = o.getString("name"),
                nodes = List(n.length()) { n.getString(it) }.toSet(),
                lat = if (o.has("lat")) o.getDouble("lat") else null,
                lon = if (o.has("lon")) o.getDouble("lon") else null,
                radius = o.optDouble("radius", Room.DEFAULT_RADIUS),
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
                put("nodes", JSONArray(r.nodes.toList()))
                r.lat?.let { put("lat", it) }
                r.lon?.let { put("lon", it) }
                put("radius", r.radius)
                if (r.samples.isNotEmpty()) put("samples", JSONArray(r.samples.map { JSONObject(it) }))
            })
        }
        prefs.edit().putString("rooms", a.toString()).apply()
    }
}

/**
 * Works out the room: the Wi-Fi map first (if any room has one), then the
 * Wi-Fi mesh node the phone is connected to, then a GPS fix near a room's
 * saved point. All need location permission (Android hides Wi-Fi addresses
 * without it). Nothing here uses the network.
 */
class RoomLocator(private val context: Context) {
    val scanner = WifiScanner(context)

    private val wifi = context.applicationContext.getSystemService(WifiManager::class.java)
    private val connectivity = context.applicationContext.getSystemService(ConnectivityManager::class.java)
    private val locations = context.applicationContext.getSystemService(LocationManager::class.java)

    @Volatile private var lastWifi: WifiInfo? = null
    private var callback: ConnectivityManager.NetworkCallback? = null

    fun hasPermission(): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED

    /**
     * On Android 12+ the access point address only comes through a network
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

    /** The connected Wi-Fi access point's address, lower case, or null. */
    @Suppress("DEPRECATION")
    fun currentNode(): String? {
        if (!hasPermission()) return null
        val info = lastWifi ?: wifi.connectionInfo
        return info?.bssid?.lowercase()?.takeIf { it != "02:00:00:00:00:00" && it != "00:00:00:00:00:00" }
    }

    /** The home Wi-Fi's name as scan results spell it, or null when not on Wi-Fi. */
    @Suppress("DEPRECATION")
    fun currentSsid(): String? {
        if (!hasPermission()) return null
        val ssid = (lastWifi ?: wifi.connectionInfo)?.ssid ?: return null
        return ssid.removeSurrounding("\"").takeIf { it.isNotEmpty() && it != "<unknown ssid>" }
    }

    /** A fresh-enough location: the last fix if under 30 s old, else a new one. */
    @SuppressLint("MissingPermission")
    suspend fun currentLocation(timeoutMs: Long = 5_000): Location? {
        if (!hasPermission()) return null
        val providers = listOf(LocationManager.FUSED_PROVIDER, LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER)
            .filter { runCatching { locations.isProviderEnabled(it) }.getOrDefault(false) }
        val recent = providers.mapNotNull { runCatching { locations.getLastKnownLocation(it) }.getOrNull() }
            .filter { SystemClock.elapsedRealtimeNanos() - it.elapsedRealtimeNanos < 30_000_000_000L }
            .minByOrNull { it.accuracy }
        if (recent != null) return recent
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null // no getCurrentLocation before Android 11
        val provider = providers.firstOrNull() ?: return null
        return withTimeoutOrNull(timeoutMs) {
            suspendCancellableCoroutine { cont ->
                val cancel = CancellationSignal()
                cont.invokeOnCancellation { cancel.cancel() }
                locations.getCurrentLocation(provider, cancel, context.mainExecutor) { cont.resume(it) }
            }
        }
    }

    /** Wi-Fi map first, then the Wi-Fi node, then GPS. */
    suspend fun detect(rooms: List<Room>, fresh: Boolean = false): RoomGuess {
        if (rooms.isEmpty()) return RoomGuess(null, "no rooms set up")
        if (!hasPermission()) return RoomGuess(null, "location permission needed")
        var detail = ""
        val known = rooms.flatMap { r -> r.samples.flatMap { it.keys } }.toSet()
        if (known.isNotEmpty()) {
            // A scan from the last 10 s is reused; otherwise scan now (about 2 s).
            val scan = scanner.scan(only = known, waitMs = 4_000, reuseMs = if (fresh) 0 else 10_000)
            if (scan.reading.isNotEmpty() && scan.ageMs <= MAX_SCAN_AGE_MS) {
                val m = WifiMap.match(rooms, scan.reading)
                detail = WifiMap.describe(m.scores)
                if (m.room != null) return RoomGuess(m.room, m.how + if (scan.fresh) "" else ", ${scan.ageMs / 1000} s old scan", detail)
                detail = m.how + if (detail.isEmpty()) "" else " ($detail)"
            } else {
                detail = "no recent Wi-Fi scan"
            }
        }
        val node = currentNode()
        if (node != null) {
            rooms.firstOrNull { node in it.nodes }?.let { return RoomGuess(it.name, "Wi-Fi node", detail) }
        }
        val placed = rooms.filter { it.lat != null && it.lon != null }
        if (placed.isEmpty()) {
            val why = when {
                known.isNotEmpty() && node == null -> "not on Wi-Fi"
                known.isNotEmpty() -> "Wi-Fi map unsure"
                node == null -> "not on Wi-Fi"
                else -> "unknown Wi-Fi node"
            }
            return RoomGuess(null, why, detail)
        }
        val fix = currentLocation() ?: return RoomGuess(null, "no GPS fix", detail)
        return gpsRoom(placed, fix.latitude, fix.longitude, fix.accuracy.toDouble()).copy(detail = detail)
    }

    companion object {
        /** GPS fixes worse than this can't tell rooms apart, so they're ignored. */
        const val MAX_ACCURACY_M = 15.0

        /** Older scan results than this (when Android throttles scans) aren't trusted. */
        const val MAX_SCAN_AGE_MS = 60_000L

        /**
         * The nearest room whose saved point is within its radius of the fix.
         * Pure, so it can be tested without a phone.
         */
        fun gpsRoom(rooms: List<Room>, lat: Double, lon: Double, accuracy: Double): RoomGuess {
            val acc = "±${accuracy.toInt()} m"
            if (accuracy > MAX_ACCURACY_M) return RoomGuess(null, "GPS too rough ($acc)")
            val nearest = rooms.mapNotNull { r -> distanceM(lat, lon, r.lat ?: return@mapNotNull null, r.lon ?: return@mapNotNull null).let { r to it } }
                .minByOrNull { it.second } ?: return RoomGuess(null, "no GPS rooms")
            val (room, d) = nearest
            return if (d <= room.radius) RoomGuess(room.name, "GPS $acc") else RoomGuess(null, "GPS: ${d.toInt()} m from ${room.name}")
        }

        fun distanceM(lat1: Double, lon1: Double, lat2: Double, lon2: Double): Double {
            val out = FloatArray(1)
            Location.distanceBetween(lat1, lon1, lat2, lon2, out)
            return out[0].toDouble()
        }
    }
}
