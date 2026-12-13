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
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * One Wi-Fi scan as signal strength (dBm, e.g. -55) per access point
 * address. Each mesh node usually shows up as two or three addresses, one per
 * band, which helps: the bands fade differently through walls.
 */
typealias Reading = Map<String, Int>

/**
 * Rolling signal profile (dBm) for one access point band in a room:
 * [mean] is the typical signal strength, [spread] is how much it varies across
 * the room (in dB), and [seen] is how many saved scans heard this band.
 *
 * Fixed-size per band (~40 bytes in JSON) regardless of how many scans are
 * confirmed over time, and self-healing against occasional signal spikes.
 */
data class BandStats(
    val mean: Double,
    val spread: Double = DEFAULT_SPREAD,
    val seen: Int = 1,
) {
    /** Incorporate a newly confirmed signal reading [dbm] into this band's stats. */
    fun include(dbm: Int): BandStats {
        val nextSeen = seen + 1
        val window = nextSeen.coerceAtMost(25)
        val nextMean = mean + (dbm - mean) / window
        val dev = abs(dbm - nextMean)
        // Widen briskly when the user confirms a new spot outside the current spread,
        // and tighten gently back when scans stay close to the mean.
        val nextSpread = if (dev > spread) {
            spread + 0.6 * (dev - spread)
        } else {
            spread + (dev - spread) / window
        }
        return BandStats(
            mean = nextMean,
            spread = nextSpread.coerceIn(MIN_SPREAD, MAX_SPREAD),
            seen = nextSeen,
        )
    }

    companion object {
        const val DEFAULT_SPREAD = 4.0
        const val MIN_SPREAD = 3.0
        const val MAX_SPREAD = 14.0
    }
}

/**
 * Wi-Fi room matching using compact per-band [BandStats] (mean + spread).
 * Pure, so it can be unit-tested without a phone.
 */
object WifiMap {
    /** Stands in for "can't hear it": a little below what phones still report. */
    const val FLOOR = -95
    /** Minimum readings needed when saving a walk-around map. */
    const val MIN_SAMPLES = 3
    /** Suggested readings for a thorough full-room walk-around map. */
    const val SUGGESTED_SAMPLES = 12
    /** Farther than this (RMS dB) from every room means no automatic match (closest is still offered). */
    const val MAX_DISTANCE = 9.0
    /** No room's tolerance is tighter than this (dB): readings in one spot vary this much. */
    const val MIN_TOLERANCE = 3.5
    /** The best room has to beat the next one by this much (dB) for an automatic match. */
    const val MIN_MARGIN = 1.5
    /** Pull toward a band's mean when inside its spread, so overlapping rooms still separate. */
    private const val CENTER_WEIGHT = 0.35
    /** Another room within this distance (dB) of a confirmed spot has its overlapping spread tightened. */
    const val CONFLICT_DISTANCE = 3.5

    data class Score(val room: String, val distance: Double)

    /**
     * [room] is the confident match (null when unsure). [closest] is always the
     * nearest mapped room whenever at least one mapped room was compared, so the
     * UI can offer "Closest: Office — confirm & save scan".
     */
    data class Match(
        val room: String?,
        val closest: Score?,
        val scores: List<Score>,
        val how: String,
    )

    /** Outcome of confirming or correcting which room a scan belongs to. */
    data class Correction(
        val rooms: List<Room>,
        val whyWrong: String,
        val actionTaken: String,
        val savedScan: Boolean,
    )

    /** Merge one confirmed [reading] into [room]'s per-band stats. */
    fun merge(room: Room, reading: Reading): Room {
        if (reading.isEmpty()) return room
        val updated = room.bands.toMutableMap()
        for ((id, dbm) in reading) {
            updated[id] = updated[id]?.include(dbm) ?: BandStats(dbm.toDouble(), BandStats.DEFAULT_SPREAD, 1)
        }
        return room.copy(bands = updated, scans = room.scans + 1)
    }

    /** Fold multiple [readings] into [room] (replacing existing stats when [keepExisting] is false). */
    fun mergeAll(room: Room, readings: List<Reading>, keepExisting: Boolean = true): Room {
        val start = if (keepExisting) room else Room(room.name)
        return readings.fold(start, ::merge)
    }

    /** Root-mean-square difference in dBm between two individual readings. */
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
     * Distance (RMS dB) from [r] to [room]'s rolling [BandStats]: readings
     * within `mean ± spread` pay only a gentle center offset, while readings
     * outside `spread` pay the full excess distance in dB.
     */
    fun roomDistance(room: Room, r: Reading): Double {
        if (!room.isMapped) return Double.MAX_VALUE
        val ids = room.bands.keys + r.keys
        if (ids.isEmpty()) return Double.MAX_VALUE
        var sum = 0.0
        for (id in ids) {
            val b = room.bands[id]
            val v = r[id]
            val diffSq = when {
                b != null && v != null -> {
                    val diff = abs(v - b.mean)
                    val excess = (diff - b.spread).coerceAtLeast(0.0)
                    val within = CENTER_WEIGHT * diff
                    excess * excess + within * within
                }
                b == null && v != null -> {
                    val excess = (v - FLOOR).coerceAtLeast(0).toDouble()
                    excess * excess
                }
                b != null -> {
                    // If this room itself missed this band in over half its scans,
                    // not hearing it (FLOOR) is normal here.
                    if (room.scans >= 4 && b.seen * 2 < room.scans) {
                        val within = CENTER_WEIGHT * abs(FLOOR - b.mean) * (b.seen.toDouble() / room.scans)
                        within * within
                    } else {
                        val diff = abs(FLOOR - b.mean)
                        val excess = (diff - b.spread).coerceAtLeast(0.0)
                        val within = CENTER_WEIGHT * diff
                        excess * excess + within * within
                    }
                }
                else -> 0.0
            }
            sum += diffSq
        }
        return sqrt(sum / ids.size)
    }

    /**
     * Allowed distance (dB) for an automatic match on [room]. A room with only
     * 1-2 scans gets [MAX_DISTANCE] until more spots are confirmed; a room with
     * many scans settles to a threshold proportional to its learned spread.
     */
    fun tolerance(room: Room): Double {
        if (room.scans <= 2 || room.bands.isEmpty()) return MAX_DISTANCE
        val avgSpread = room.bands.values.map { it.spread }.average()
        val settled = (CENTER_WEIGHT * avgSpread + 2.5).coerceIn(MIN_TOLERANCE, MAX_DISTANCE)
        if (room.scans >= 10) return settled
        val t = (room.scans - 2) / 8.0
        return MAX_DISTANCE + (settled - MAX_DISTANCE) * t
    }

    /**
     * Match [reading] against [rooms]. When no room is within strict tolerance
     * or margin, [Match.room] is null while [Match.closest] still reports the
     * nearest candidate so the user can confirm it in one tap.
     */
    fun match(rooms: List<Room>, reading: Reading, trustedNetwork: Boolean = false): Match {
        val mapped = rooms.filter { it.isMapped }
        if (mapped.isEmpty()) return Match(null, null, emptyList(), "no mapped rooms")
        val known = mapped.flatMap { it.bands.keys }.toSet()
        val r = if (trustedNetwork) reading else reading.filterKeys { it in known }
        if (r.isEmpty()) return Match(null, null, emptyList(), "no mapped Wi-Fi in range")
        val scores = mapped.map { room ->
            Score(room.name, roomDistance(room, r))
        }.sortedBy { it.distance }
        val best = scores[0]
        val next = scores.getOrNull(1)
        val db = "%.1f".format(best.distance)
        val allowed = tolerance(mapped.first { it.name == best.room })
        return when {
            best.distance > allowed ->
                Match(null, best, scores, "closest is ${best.room} ($db dB, allows ${"%.1f".format(allowed)})")
            next != null && next.distance - best.distance < MIN_MARGIN ->
                Match(null, best, scores, "closest is ${best.room} ($db dB, near ${next.room} ${"%.1f".format(next.distance)})")
            else -> Match(best.room, best, scores, "Wi-Fi, $db dB")
        }
    }

    /**
     * User confirmed or selected [actualRoom] for [reading]: explain why
     * [guessedRoom] had matched (or why no exact match was found) if applicable,
     * fold [reading] into [actualRoom]'s rolling stats, and gently tighten any
     * other room whose spread overlapped this spot.
     */
    fun correct(
        rooms: List<Room>,
        actualRoom: String,
        guessedRoom: String?,
        reading: Reading,
        scanFresh: Boolean = true,
        scanAgeMs: Long = 0L,
        trustedNetwork: Boolean = true,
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
                whyWrong = if (guessedRoom != actualRoom) "No home Wi-Fi signals were captured in this scan." else "",
                actionTaken = "Selected $actualRoom (no Wi-Fi scan to save).",
                savedScan = false,
            )
        }

        val whyWrong = if (guessedRoom == actualRoom) {
            ""
        } else {
            explainMismatch(actual, guessed, actualDb, guessedDb, before, reading, scanFresh, scanAgeMs)
        }

        var tightenedRoom: String? = null
        val updated = baseRooms.map { r ->
            when {
                r.name == actualRoom -> merge(r, reading)
                r.isMapped && roomDistance(r, reading) <= CONFLICT_DISTANCE -> {
                    val (tightened, changed) = tightenOverlap(r, reading)
                    if (changed && tightenedRoom == null) tightenedRoom = r.name
                    tightened
                }
                else -> r
            }
        }

        val updatedRoom = updated.first { it.name == actualRoom }
        val ageNote = if (!scanFresh && scanAgeMs >= 5_000L && scanAgeMs < Long.MAX_VALUE) {
            " (from ${scanAgeMs / 1000}s-old scan)"
        } else {
            ""
        }
        val actionTaken = buildString {
            append("Saved scan to $actualRoom$ageNote (${updatedRoom.scans} scan${if (updatedRoom.scans == 1) "" else "s"} · ${updatedRoom.bands.size} band${if (updatedRoom.bands.size == 1) "" else "s"})")
            if (tightenedRoom != null) append(" and tightened $tightenedRoom's overlapping spread")
            append(".")
        }

        return Correction(rooms = updated, whyWrong = whyWrong, actionTaken = actionTaken, savedScan = true)
    }

    /**
     * When another room's spread stretched far from its own mean and covered
     * [reading], pull that band's spread back inside the gap.
     */
    private fun tightenOverlap(room: Room, reading: Reading): Pair<Room, Boolean> {
        var changed = false
        val adjusted = room.bands.mapValues { (id, b) ->
            val v = reading[id] ?: return@mapValues b
            val diff = abs(v - b.mean)
            if (diff > BandStats.MIN_SPREAD + 2.0 && b.spread >= diff - 1.5) {
                val tighter = (diff - 2.5).coerceIn(BandStats.MIN_SPREAD, b.spread)
                if (tighter < b.spread - 0.1) {
                    changed = true
                    return@mapValues b.copy(spread = tighter)
                }
            }
            b
        }
        return room.copy(bands = adjusted) to changed
    }

    private fun explainMismatch(
        actual: Room,
        guessed: Room?,
        actualDb: Double?,
        guessedDb: Double?,
        before: Match,
        reading: Reading,
        scanFresh: Boolean,
        scanAgeMs: Long,
    ): String {
        val stalePrefix = if (!scanFresh && scanAgeMs > 15_000L && scanAgeMs < Long.MAX_VALUE) {
            "Android reused a ${scanAgeMs / 1000}s-old throttled scan. "
        } else {
            ""
        }
        if (!actual.isMapped) {
            return stalePrefix + if (guessed != null && guessedDb != null) {
                "${actual.name} had no Wi-Fi profile yet, so ${guessed.name} (${"%.1f".format(guessedDb)} dB) matched instead."
            } else {
                "${actual.name} had no Wi-Fi profile saved yet."
            }
        }
        val missingStrong = reading.filter { (id, dbm) -> id !in actual.bands && dbm >= -75 }
        if (missingStrong.isNotEmpty()) {
            val strongest = missingStrong.maxBy { it.value }
            val vs = if (guessed != null && guessedDb != null) " while ${guessed.name} was ${"%.1f".format(guessedDb)} dB" else ""
            return stalePrefix + "${actual.name}'s profile didn't include ${missingStrong.size} Wi-Fi band${if (missingStrong.size == 1) "" else "s"} heard here " +
                "(…${strongest.key.takeLast(8)} at ${strongest.value} dBm), putting ${actual.name} at ${"%.1f".format(actualDb ?: 0.0)} dB$vs."
        }
        if (guessed != null && guessedDb != null && actualDb != null) {
            return stalePrefix + "Signals here were closer to ${guessed.name} (${"%.1f".format(guessedDb)} dB) than ${actual.name} (${"%.1f".format(actualDb)} dB)."
        }
        val tol = tolerance(actual)
        val runnerUp = before.scores.firstOrNull { it.room != actual.name }
        return stalePrefix + when {
            actualDb != null && actualDb > tol ->
                "This spot was ${"%.1f".format(actualDb)} dB from ${actual.name} (its profile allowed up to ${"%.1f".format(tol)} dB) — confirming widens ${actual.name} to cover here."
            actualDb != null && runnerUp != null && abs(runnerUp.distance - actualDb) < MIN_MARGIN ->
                "${actual.name} (${"%.1f".format(actualDb)} dB) and ${runnerUp.room} (${"%.1f".format(runnerUp.distance)} dB) were within ${MIN_MARGIN} dB."
            else ->
                "Signals here were outside ${actual.name}'s previous spread."
        }
    }

    /** Stored band stats sorted strongest first, formatted for UI inspection. */
    fun bandsSorted(room: Room): List<Pair<String, BandStats>> =
        room.bands.entries
            .map { it.key to it.value }
            .sortedByDescending { it.second.mean }

    /** Format one band's stats, e.g. "-56 dBm ± 4 dB". */
    fun formatBand(b: BandStats): String =
        "${b.mean.roundToInt()} dBm ± ${"%.1f".format(b.spread)} dB"

    /** "Office 1.2, Kitchen 9.8 dB" */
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
