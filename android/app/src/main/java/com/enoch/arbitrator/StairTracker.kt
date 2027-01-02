package com.enoch.arbitrator

import kotlin.math.abs
import kotlin.math.pow

/**
 * Turns barometer readings into "metres climbed since this walk started", the
 * way fitness apps count floors. One storey is about 3 m, roughly 0.36 hPa.
 *
 * The baseline is the pressure from just before the walk began (readings the
 * sensor hub batched while the phone sat still), so the first few steps up a
 * staircase, taken before the step detector reacts, still count. Weather moves
 * pressure too, but only by a fraction of a storey over the length of a walk.
 *
 * It also notices a flight taken while no steps were counted ([missedClimb]):
 * step sensors miss some walks altogether, stairs included. A phone picked up
 * or squeezed can look the same, so it remembers the pressure from before such
 * a climb and notices when the phone is back at it ([backAtHeight]).
 *
 * Plain Kotlin; timestamps are sensor nanoseconds. Main thread only.
 */
class StairTracker {
    private data class Sample(val ns: Long, val hPa: Float)

    private val samples = ArrayDeque<Sample>()
    private var walkStartNs: Long? = null
    private var baseline: Float? = null
    /** Readings up to here belong to a walk that was already reported. */
    private var usedUpToNs = 0L
    /** Before the last climb without steps, until [COMPARE_NS] later. */
    private var before: Sample? = null
    /** Since when the phone has been back at that height. */
    private var backSinceNs: Long? = null

    /** A barometer reading. Keeps about the last [KEEP_NS] of them. */
    fun add(ns: Long, hPa: Float) {
        if (hPa !in 300f..1200f) return
        samples.addLast(Sample(ns, hPa))
        while (samples.size > 2 && ns - samples.first().ns > KEEP_NS) samples.removeFirst()
        val start = walkStartNs ?: return
        if (baseline == null && ns > start + SETTLE_NS) baseline = baselineFor(start)
    }

    /** A walk started; [ns] is the first motion event's time. */
    fun startWalk(ns: Long) {
        // The step detector reacts a few steps in, so the walk began a bit earlier.
        val start = ns - LEAD_NS
        walkStartNs = start
        baseline = null
        if (samples.isNotEmpty() && samples.last().ns > start + SETTLE_NS) baseline = baselineFor(start)
    }

    fun endWalk() {
        walkStartNs = null
        baseline = null
        usedUpToNs = samples.lastOrNull()?.ns ?: usedUpToNs
    }

    /**
     * With no walk going on: when the phone has just gone up or down by about
     * half a storey anyway, the time to call [startWalk] with, so that the climb
     * is measured from before it. Null otherwise. Most of it has to have happened
     * within [SUDDEN_NS], as on stairs: weather and doors move the pressure slower.
     */
    fun missedClimb(): Long? {
        if (walkStartNs != null) return null
        val last = samples.lastOrNull()?.ns ?: return null
        val start = last - LOOK_BACK_NS
        val from = samples.filter { it.ns in (start - BEFORE_NS)..start && it.ns > usedUpToNs }.map { it.hPa }
        if (from.size < 3) return null
        val now = altitude(recent() ?: return null)
        val climb = now - altitude(median(from))
        if (abs(climb) < MISSED_CLIMB_M) return null
        return if (suddenShare(start, climb) >= SUDDEN_SHARE) start + LEAD_NS else null
    }

    /**
     * The largest share of [climb] that happened within [SUDDEN_NS], at any time
     * since [start]: a flight just after a walk is only noticed once it is over.
     */
    private fun suddenShare(start: Long, climb: Float): Float {
        val since = samples.filter { it.ns >= start - RECENT_NS }
        // Medians of three, as a single reading can be off by metres.
        val heights = since.windowed(3) { w -> w[1].ns to altitude(median(w.map { it.hPa })) }
        return heights.maxOfOrNull { (ns, m) ->
            val then = heights.first { ns - it.first <= SUDDEN_NS }.second
            (m - then) / climb
        } ?: 0f
    }

    /**
     * Call when [missedClimb] starts a walk: remembers the height from before
     * it. False while an earlier one is still being compared with, as that is
     * the last height known to be right.
     */
    fun rememberHeight(): Boolean {
        val last = samples.lastOrNull()?.ns ?: return false
        if (before != null) return false
        val start = last - LOOK_BACK_NS
        val from = samples.filter { it.ns in (start - BEFORE_NS)..start && it.ns > usedUpToNs }.map { it.hPa }
        if (from.isEmpty()) return false
        before = Sample(last, median(from))
        backSinceNs = null
        return true
    }

    /**
     * Whether the phone is back at the height from before the last climb without
     * steps, and has been for [BACK_FOR_NS]. True once; then that climb is done
     * with. Weather moves the pressure too, so this only looks for [COMPARE_NS].
     */
    fun backAtHeight(): Boolean {
        val was = before ?: return false
        val last = samples.lastOrNull()?.ns ?: return false
        if (last - was.ns > COMPARE_NS) {
            before = null
            return false
        }
        if (abs(altitude(recent() ?: return false) - altitude(was.hPa)) > BACK_WITHIN_M) {
            backSinceNs = null
            return false
        }
        val since = backSinceNs ?: last.also { backSinceNs = it }
        if (last - since < BACK_FOR_NS) return false
        before = null
        return true
    }

    /** The last minute of readings, oldest first: seconds ago and hPa. For the log. */
    fun lastMinute(): List<Pair<Float, Float>> {
        val last = samples.lastOrNull()?.ns ?: return emptyList()
        return samples.filter { last - it.ns <= 60 * SECOND }.map { (last - it.ns) / SECOND.toFloat() to it.hPa }
    }

    /** Metres climbed (negative = down) since the walk started, or null with no readings yet. */
    fun climbM(): Float? {
        val base = baseline ?: return if (walkStartNs != null && samples.isNotEmpty()) 0f else null
        return altitude(recent() ?: return null) - altitude(base)
    }

    /** Median of the last [RECENT_NS]: a single reading can be off by metres. */
    private fun recent(): Float? {
        val last = samples.lastOrNull() ?: return null
        val inWindow = samples.takeLastWhile { last.ns - it.ns <= RECENT_NS }
        return median((if (inWindow.size < 3) samples.takeLast(3) else inWindow).map { it.hPa })
    }

    /** The same formula as Android's SensorManager.getAltitude. */
    private fun altitude(hPa: Float) = 44330f * (1f - (hPa / 1013.25f).pow(1f / 5.255f))

    private fun median(of: List<Float>) = of.sorted()[of.size / 2]

    /** Median of the readings in the half minute before [start], or else of the first ones after it. */
    private fun baselineFor(start: Long): Float? {
        val before = samples.filter { it.ns in (start - BEFORE_NS)..start && it.ns > usedUpToNs }.map { it.hPa }
        val pick = before.ifEmpty { samples.filter { it.ns > start }.take(3).map { it.hPa } }
        return if (pick.isEmpty()) null else median(pick)
    }

    companion object {
        private const val SECOND = 1_000_000_000L
        private const val KEEP_NS = 120 * SECOND
        private const val BEFORE_NS = 30 * SECOND
        private const val LEAD_NS = 3 * SECOND
        private const val SETTLE_NS = 1 * SECOND
        private const val RECENT_NS = 5 * SECOND / 2
        /** A flight takes 10 to 15 s, so it began after this. */
        private const val LOOK_BACK_NS = 20 * SECOND
        private const val MISSED_CLIMB_M = 1.5f
        /** This share of a climb without steps has to be this recent. */
        private const val SUDDEN_NS = 10 * SECOND
        private const val SUDDEN_SHARE = 0.6f
        /** Well under the lowest storey, with room for weather and a phone held higher. */
        private const val BACK_WITHIN_M = 0.7f
        private const val BACK_FOR_NS = 3 * SECOND
        private const val COMPARE_NS = 15 * 60 * SECOND
    }
}
