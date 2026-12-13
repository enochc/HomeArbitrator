package com.enoch.homevoice

import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.wifi.WifiManager
import android.os.SystemClock
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.math.sqrt

/**
 * One Wi-Fi scan as signal strength (dBm, e.g. -55) per access point
 * address. Each Velop node usually shows up as two or three addresses, one per
 * band, which helps: the bands fade differently through walls.
 */
typealias Reading = Map<String, Int>

/**
 * Wi-Fi fingerprinting: a room's map is the readings taken while walking
 * around it, and a new reading belongs to the room whose readings it is
 * closest to. Pure, so it's tested without a phone.
 */
object WifiMap {
    /** Stands in for "can't hear it": a little below what phones still report. */
    const val FLOOR = -95
    /** Readings kept per room. */
    const val MAX_SAMPLES = 120
    /** Readings needed before a map can be saved. */
    const val MIN_SAMPLES = 3
    /** How many of a room's closest readings are averaged. */
    const val K = 3
    /** Farther than this (RMS dB) from every room means "not in a mapped room". */
    const val MAX_DISTANCE = 9.0
    /** The best room has to beat the next one by this much (dB). */
    const val MIN_MARGIN = 1.5

    data class Score(val room: String, val distance: Double)

    /** The room (null if unsure), every room's score, and a short reason. */
    data class Match(val room: String?, val scores: List<Score>, val how: String)

    /**
     * Root-mean-square difference in dBm over the access points either
     * reading hears; one the other can't hear counts as [FLOOR].
     */
    fun distance(a: Reading, b: Reading): Double {
        var sum = 0.0
        var n = 0
        for (id in a.keys + b.keys) {
            val d = (a[id] ?: FLOOR) - (b[id] ?: FLOOR)
            sum += d * d
            n++
        }
        return if (n == 0) Double.MAX_VALUE else sqrt(sum / n)
    }

    fun match(rooms: List<Room>, reading: Reading): Match {
        val mapped = rooms.filter { it.samples.isNotEmpty() }
        if (mapped.isEmpty()) return Match(null, emptyList(), "no mapped rooms")
        // Only access points some map knows: a neighbor's router coming and
        // going says nothing about which room this is.
        val known = mapped.flatMap { r -> r.samples.flatMap { it.keys } }.toSet()
        val r = reading.filterKeys { it in known }
        if (r.isEmpty()) return Match(null, emptyList(), "no mapped Wi-Fi in range")
        val scores = mapped.map { room ->
            Score(room.name, room.samples.map { distance(r, it) }.sorted().take(K).average())
        }.sortedBy { it.distance }
        val best = scores[0]
        val next = scores.getOrNull(1)
        val db = "%.1f".format(best.distance)
        return when {
            best.distance > MAX_DISTANCE -> Match(null, scores, "Wi-Fi map: nearest is ${best.room}, $db dB off")
            next != null && next.distance - best.distance < MIN_MARGIN ->
                Match(null, scores, "Wi-Fi map: between ${best.room} and ${next.room}")
            else -> Match(best.room, scores, "Wi-Fi map, $db dB")
        }
    }

    /** Weakest to strongest signal per access point, strongest first, for showing a map. */
    fun ranges(samples: List<Reading>): List<Pair<String, IntRange>> =
        samples.flatMap { it.entries }
            .groupBy({ it.key }, { it.value })
            .map { (id, levels) -> id to (levels.min()..levels.max()) }
            .sortedByDescending { it.second.last }

    /** "Office 3.2, Kitchen 9.8 dB" */
    fun describe(scores: List<Score>): String =
        if (scores.isEmpty()) "" else scores.joinToString(", ") { "${it.room} ${"%.1f".format(it.distance)}" } + " dB"
}

/**
 * Wi-Fi scans. Android lets an app start 4 scans every 2 minutes unless
 * Developer options > Wi-Fi scan throttling is off; a throttled request gets
 * the last results instead, which [Scan.ageMs] shows. Scanning is a local
 * radio listen: nothing goes over the network.
 */
class WifiScanner(context: Context) {
    private val app = context.applicationContext
    private val wifi = app.getSystemService(WifiManager::class.java)

    /**
     * [fresh] is false when Android refused a new scan and these are older
     * results. [ranging] are the access points that answer Wi-Fi RTT
     * (802.11mc), which measures distance to about a meter instead of
     * guessing it from signal strength.
     */
    data class Scan(val reading: Reading, val fresh: Boolean, val ageMs: Long, val ranging: Set<String> = emptySet())

    /**
     * Scan and return what was heard. [ssid] keeps only that network (the
     * home Wi-Fi while mapping); [only] keeps only those addresses.
     */
    @SuppressLint("MissingPermission")
    @Suppress("DEPRECATION")
    suspend fun scan(ssid: String? = null, only: Set<String>? = null, waitMs: Long = 6_000, reuseMs: Long = 0): Scan {
        if (reuseMs > 0) {
            // A scan this recent (ours, the system's or another app's) will do.
            val last = results(ssid, only)
            if (last.reading.isNotEmpty() && last.ageMs <= reuseMs) return last
        }
        val done = CompletableDeferred<Boolean>()
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(c: Context, i: Intent) {
                done.complete(i.getBooleanExtra(WifiManager.EXTRA_RESULTS_UPDATED, false))
            }
        }
        ContextCompat.registerReceiver(
            app, receiver, IntentFilter(WifiManager.SCAN_RESULTS_AVAILABLE_ACTION), ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        val fresh = try {
            val started = runCatching { wifi.startScan() }.getOrDefault(false)
            started && (withTimeoutOrNull(waitMs) { done.await() } ?: false)
        } finally {
            runCatching { app.unregisterReceiver(receiver) }
        }
        return results(ssid, only).copy(fresh = fresh)
    }

    @SuppressLint("MissingPermission")
    @Suppress("DEPRECATION")
    private fun results(ssid: String?, only: Set<String>?): Scan {
        val results = runCatching { wifi.scanResults }.getOrNull().orEmpty()
            .filter { ssid == null || it.SSID == ssid }
            .filter { only == null || it.BSSID.lowercase() in only }
        val nowUs = SystemClock.elapsedRealtime() * 1000
        val newest = results.maxOfOrNull { it.timestamp } ?: 0L
        val reading = results.groupBy { it.BSSID.lowercase() }.mapValues { (_, r) -> r.maxOf { it.level } }
        val ranging = results.filter { it.is80211mcResponder }.map { it.BSSID.lowercase() }.toSet()
        return Scan(reading, false, if (newest == 0L) Long.MAX_VALUE else (nowUs - newest) / 1000, ranging)
    }
}
