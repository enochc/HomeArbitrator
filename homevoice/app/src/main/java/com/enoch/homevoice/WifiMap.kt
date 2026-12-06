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
import kotlin.math.abs
import kotlin.math.sqrt

/**
 * One Wi-Fi scan as signal strength (dBm, e.g. -55) per access point
 * address. Each mesh node usually shows up as two or three addresses, one per
 * band, which helps: the bands fade differently through walls.
 */
typealias Reading = Map<String, Int>

/**
 * Wi-Fi fingerprinting: a room's map is the readings taken in it, and a new
 * reading belongs to the room whose readings it is closest to. Pure, so it's
 * tested without a phone.
 */
object WifiMap {
    /** Stands in for "can't hear it": a little below what phones still report. */
    const val FLOOR = -95
    /** Readings kept per room. */
    const val MAX_SAMPLES = 120
    /** Minimum readings needed when saving a walk-around map. */
    const val MIN_SAMPLES = 3
    /** Suggested readings for a thorough full-room walk-around map. */
    const val SUGGESTED_SAMPLES = 12
    /** Up to this many nearby readings in a room are averaged. */
    const val K = 3
    /** Only neighbors within this many dB of a room's closest reading are averaged with it. */
    const val NEIGHBOR_SLACK = 3.5
    /** Farther than this (RMS dB) from every room means "not in a mapped room". */
    const val MAX_DISTANCE = 9.0
    /** No room's tolerance is tighter than this (dB): readings in one spot vary this much. */
    const val MIN_TOLERANCE = 3.5
    /** The best room has to beat the next one by this much (dB). */
    const val MIN_MARGIN = 1.5
    /** Readings in another room closer than this (dB) to a confirmed spot are treated as stray overlap. */
    const val CONFLICT_DISTANCE = 4.5
    /** Cached scans older than this (ms) won't be saved into a room's map automatically. */
    const val MAX_LEARN_AGE_MS = 20_000L

    data class Score(val room: String, val distance: Double)

    /** The room (null if unsure), every mapped room's score, and a short reason. */
    data class Match(val room: String?, val scores: List<Score>, val how: String)

    /** Outcome of telling the app which room a scan actually belongs to. */
    data class Correction(
        val rooms: List<Room>,
        val whyWrong: String,
        val actionTaken: String,
        val savedScan: Boolean,
    )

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

    /**
     * Distance from [r] to [samples]: averages up to [K] closest samples that
     * are in the same neighborhood (within [NEIGHBOR_SLACK] of the closest), so
     * a single spot-scan in one corner isn't dragged off by scans on the far
     * side of the room.
     */
    fun roomDistance(samples: List<Reading>, r: Reading): Double {
        if (samples.isEmpty()) return Double.MAX_VALUE
        val sorted = samples.map { distance(r, it) }.sorted()
        val best = sorted[0]
        return sorted.take(K).filter { it <= best + NEIGHBOR_SLACK }.average()
    }

    /**
     * How far a reading may be from a room's readings and still count as that
     * room (RMS dB). Learned from the map itself: how far each reading is
     * from its nearest neighbors in the same room (leave one out), taking the
     * 90th percentile, with some slack. Fewer than 4 readings: [MAX_DISTANCE].
     */
    fun tolerance(samples: List<Reading>): Double {
        if (samples.size < 4) return MAX_DISTANCE
        val own = samples.indices.map { i ->
            val near = samples.indices.asSequence().filter { it != i }.map { distance(samples[i], samples[it]) }.sorted().toList()
            val best = near[0]
            near.take(K).filter { it <= best + NEIGHBOR_SLACK }.average()
        }.sorted()
        val p90 = own[((own.size - 1) * 0.9).toInt()]
        return (p90 * 1.5 + 1.0).coerceIn(MIN_TOLERANCE, MAX_DISTANCE)
    }

    /**
     * Match [reading] against [rooms]. When [trustedNetwork] is true, [reading]
     * has already been filtered to the home Wi-Fi SSID, so strong unmapped
     * home mesh nodes still count against rooms that never heard them. When
     * false, only BSSIDs present in some room's map are compared so a
     * neighbor's router coming and going changes nothing.
     */
    fun match(rooms: List<Room>, reading: Reading, trustedNetwork: Boolean = false): Match {
        val mapped = rooms.filter { it.samples.isNotEmpty() }
        if (mapped.isEmpty()) return Match(null, emptyList(), "no mapped rooms")
        val known = mapped.flatMap { r -> r.samples.flatMap { it.keys } }.toSet()
        val r = if (trustedNetwork) reading else reading.filterKeys { it in known }
        if (r.isEmpty()) return Match(null, emptyList(), "no mapped Wi-Fi in range")
        val scores = mapped.map { room ->
            Score(room.name, roomDistance(room.samples, r))
        }.sortedBy { it.distance }
        val best = scores[0]
        val next = scores.getOrNull(1)
        val db = "%.1f".format(best.distance)
        val allowed = tolerance(mapped.first { it.name == best.room }.samples)
        return when {
            best.distance > allowed ->
                Match(null, scores, "Wi-Fi map: nearest is ${best.room}, $db dB off (allows ${"%.1f".format(allowed)})")
            next != null && next.distance - best.distance < MIN_MARGIN ->
                Match(null, scores, "Wi-Fi map: between ${best.room} and ${next.room}")
            else -> Match(best.room, scores, "Wi-Fi map, $db dB")
        }
    }

    /**
     * Diagnose why [guessedRoom] was chosen instead of [actualRoom] for
     * [reading], and update [rooms] with [reading] when the scan is fresh
     * enough (unless [forceSave] is true).
     */
    fun correct(
        rooms: List<Room>,
        actualRoom: String,
        guessedRoom: String?,
        reading: Reading,
        scanFresh: Boolean = true,
        scanAgeMs: Long = 0L,
        trustedNetwork: Boolean = true,
        forceSave: Boolean = false,
    ): Correction {
        val baseRooms = if (rooms.any { it.name == actualRoom }) rooms else rooms + Room(actualRoom)
        val before = match(baseRooms, reading, trustedNetwork)
        val actual = baseRooms.first { it.name == actualRoom }
        val guessed = guessedRoom?.let { g -> baseRooms.firstOrNull { it.name == g } }
        val actualDb = before.scores.firstOrNull { it.room == actualRoom }?.distance
        val guessedDb = guessedRoom?.let { g -> before.scores.firstOrNull { it.room == g }?.distance }

        if (reading.isEmpty()) {
            return Correction(
                rooms = baseRooms,
                whyWrong = "No home Wi-Fi signals were captured in this scan (check Wi-Fi connection and location permission).",
                actionTaken = "Set current room to $actualRoom without changing Wi-Fi maps.",
                savedScan = false,
            )
        }

        val stale = !forceSave && !scanFresh && scanAgeMs > MAX_LEARN_AGE_MS
        if (stale) {
            val secs = scanAgeMs / 1000
            val why = if (guessedRoom != null && guessedRoom != actualRoom) {
                "Android returned a cached Wi-Fi scan from ${secs}s ago (scan throttling is on), likely from before you moved into $actualRoom — that older scan matched $guessedRoom."
            } else {
                "Android returned a cached Wi-Fi scan from ${secs}s ago because Wi-Fi scan throttling is on."
            }
            return Correction(
                rooms = baseRooms,
                whyWrong = why,
                actionTaken = "Set current room to $actualRoom. Skipped saving the ${secs}s-old scan so an older room's signal doesn't pollute $actualRoom.",
                savedScan = false,
            )
        }

        val whyWrong = explainMismatch(actual, guessed, actualDb, guessedDb, before, reading)

        // Add this scan to actualRoom, and trim stray overlapping scans from other rooms
        // when those other rooms still have plenty of non-overlapping scans of their own.
        var prunedRoom: String? = null
        var prunedCount = 0
        var heavyOverlapRoom: String? = null
        val updated = baseRooms.map { r ->
            if (r.name == actualRoom) {
                r.copy(samples = (r.samples + reading).takeLast(MAX_SAMPLES))
            } else if (r.samples.isNotEmpty()) {
                val (overlapping, distinct) = r.samples.partition { distance(reading, it) <= CONFLICT_DISTANCE }
                when {
                    overlapping.isNotEmpty() && distinct.size >= MIN_SAMPLES -> {
                        if (overlapping.size > prunedCount) {
                            prunedRoom = r.name
                            prunedCount = overlapping.size
                        }
                        r.copy(samples = distinct)
                    }
                    overlapping.isNotEmpty() -> {
                        if (heavyOverlapRoom == null) heavyOverlapRoom = r.name
                        r
                    }
                    else -> r
                }
            } else {
                r
            }
        }

        val totalNow = updated.first { it.name == actualRoom }.samples.size
        val actionTaken = buildString {
            append("Saved this Wi-Fi scan to $actualRoom ($totalNow scan${if (totalNow == 1) "" else "s"} total)")
            if (prunedRoom != null && prunedCount > 0) {
                append(" and removed $prunedCount overlapping scan${if (prunedCount == 1) "" else "s"} from $prunedRoom")
            }
            append(".")
            if (heavyOverlapRoom != null) {
                append(" Note: $heavyOverlapRoom's saved scans strongly overlap this spot — consider re-mapping $heavyOverlapRoom from inside that room.")
            }
        }

        return Correction(rooms = updated, whyWrong = whyWrong, actionTaken = actionTaken, savedScan = true)
    }

    private fun explainMismatch(
        actual: Room,
        guessed: Room?,
        actualDb: Double?,
        guessedDb: Double?,
        before: Match,
        reading: Reading,
    ): String {
        if (guessed?.name == actual.name) {
            return "Already matched ${actual.name}" + (actualDb?.let { " (${"%.1f".format(it)} dB)." } ?: ".")
        }
        if (actual.samples.isEmpty()) {
            return if (guessed != null && guessedDb != null) {
                "${actual.name} had no saved Wi-Fi scans yet, so ${guessed.name} (${"%.1f".format(guessedDb)} dB) won unopposed."
            } else {
                "${actual.name} had no saved Wi-Fi scans yet."
            }
        }
        val actualKnown = actual.samples.flatMap { it.keys }.toSet()
        val missingStrong = reading.filter { (id, dbm) -> id !in actualKnown && dbm >= -75 }
        if (missingStrong.isNotEmpty()) {
            val strongest = missingStrong.maxBy { it.value }
            val vs = if (guessed != null && guessedDb != null) " while ${guessed.name} was ${"%.1f".format(guessedDb)} dB" else ""
            return "${actual.name}'s map was missing ${missingStrong.size} Wi-Fi band${if (missingStrong.size == 1) "" else "s"} heard here " +
                "(…${strongest.key.takeLast(8)} at ${strongest.value} dBm), pushing ${actual.name} to ${"%.1f".format(actualDb ?: 0.0)} dB$vs."
        }
        if (guessed != null && guessedDb != null && actualDb != null) {
            val overlap = guessed.samples.count { distance(reading, it) <= CONFLICT_DISTANCE }
            return if (overlap > 0) {
                "${guessed.name} had $overlap saved scan${if (overlap == 1) "" else "s"} very close to this spot " +
                    "(${"%.1f".format(guessedDb)} dB vs ${actual.name}'s ${"%.1f".format(actualDb)} dB) — likely recorded near a shared doorway or wall."
            } else {
                "This spot in ${actual.name} was ${"%.1f".format(actualDb)} dB from its previous scans, farther than ${guessed.name} (${"%.1f".format(guessedDb)} dB)."
            }
        }
        val tol = tolerance(actual.samples)
        val runnerUp = before.scores.firstOrNull { it.room != actual.name }
        return when {
            actualDb != null && actualDb > tol ->
                "This spot was ${"%.1f".format(actualDb)} dB from ${actual.name}'s previous scans (its map allowed up to ${"%.1f".format(tol)} dB)."
            actualDb != null && runnerUp != null && abs(runnerUp.distance - actualDb) < MIN_MARGIN ->
                "${actual.name} (${"%.1f".format(actualDb)} dB) and ${runnerUp.room} (${"%.1f".format(runnerUp.distance)} dB) were within ${MIN_MARGIN} dB, too close to call."
            else ->
                "Signal here didn't match ${actual.name}'s previous scans closely enough."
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
     * Whether Android limits this app to 4 scans every 2 minutes (Developer
     * options > Wi-Fi scan throttling). Only known on Android 11 and later.
     */
    fun throttled(): Boolean? =
        if (android.os.Build.VERSION.SDK_INT >= 30) runCatching { wifi.isScanThrottleEnabled }.getOrNull() else null

    /**
     * [fresh] is false when Android refused a new scan and these are older
     * results. [ranging] are the access points that answer Wi-Fi RTT
     * (802.11mc), which measures distance to about a meter instead of
     * guessing it from signal strength.
     */
    data class Scan(val reading: Reading, val fresh: Boolean, val ageMs: Long, val ranging: Set<String> = emptySet())

    /**
     * Scan and return what was heard. When [ssid] and [alsoInclude] are both
     * given, keeps any access point on [ssid] OR in [alsoInclude]. When only
     * [ssid] is given, keeps that network; when only [only] is given, keeps
     * those addresses.
     */
    @SuppressLint("MissingPermission")
    @Suppress("DEPRECATION")
    suspend fun scan(
        ssid: String? = null,
        only: Set<String>? = null,
        alsoInclude: Set<String> = emptySet(),
        waitMs: Long = 6_000,
        reuseMs: Long = 0,
    ): Scan {
        if (reuseMs > 0) {
            // A scan this recent (ours, the system's or another app's) will do.
            val last = results(ssid, only, alsoInclude)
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
        return results(ssid, only, alsoInclude).copy(fresh = fresh)
    }

    @SuppressLint("MissingPermission")
    @Suppress("DEPRECATION")
    private fun results(ssid: String?, only: Set<String>?, alsoInclude: Set<String>): Scan {
        val results = runCatching { wifi.scanResults }.getOrNull().orEmpty()
            .filter { r ->
                val id = r.BSSID?.lowercase().orEmpty()
                when {
                    ssid != null -> r.SSID == ssid || id in alsoInclude
                    only != null -> id in only
                    else -> true
                }
            }
        val nowUs = SystemClock.elapsedRealtime() * 1000
        val newest = results.maxOfOrNull { it.timestamp } ?: 0L
        val reading = results.groupBy { it.BSSID.lowercase() }.mapValues { (_, r) -> r.maxOf { it.level } }
        val ranging = results.filter { it.is80211mcResponder }.map { it.BSSID.lowercase() }.toSet()
        return Scan(reading, false, if (newest == 0L) Long.MAX_VALUE else (nowUs - newest) / 1000, ranging)
    }
}
