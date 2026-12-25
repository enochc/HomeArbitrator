package com.enoch.arbitrator

import android.hardware.SensorManager
import kotlin.math.abs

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
 * step sensors miss some walks altogether, stairs included.
 *
 * Plain Kotlin apart from the altitude formula; timestamps are sensor
 * nanoseconds. Main thread only.
 */
class StairTracker {
    private data class Sample(val ns: Long, val hPa: Float)

    private val samples = ArrayDeque<Sample>()
    private var walkStartNs: Long? = null
    private var baseline: Float? = null
    /** Readings up to here belong to a walk that was already reported. */
    private var usedUpToNs = 0L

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
     * is measured from before it. Null otherwise. Weather and doors move the
     * pressure less than this in [LOOK_BACK_NS].
     */
    fun missedClimb(): Long? {
        if (walkStartNs != null) return null
        val last = samples.lastOrNull()?.ns ?: return null
        val start = last - LOOK_BACK_NS
        val before = samples.filter { it.ns in (start - BEFORE_NS)..start && it.ns > usedUpToNs }.map { it.hPa }
        if (before.size < 3) return null
        val climb = altitude(recent() ?: return null) - altitude(median(before))
        return if (abs(climb) >= MISSED_CLIMB_M) start + LEAD_NS else null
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

    private fun altitude(hPa: Float) = SensorManager.getAltitude(SensorManager.PRESSURE_STANDARD_ATMOSPHERE, hPa)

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
    }
}
