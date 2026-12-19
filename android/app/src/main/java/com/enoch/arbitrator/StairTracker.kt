package com.enoch.arbitrator

import android.hardware.SensorManager

/**
 * Turns barometer readings into "metres climbed since this walk started", the
 * way fitness apps count floors. One storey is about 3 m, roughly 0.36 hPa.
 *
 * The baseline is the pressure from just before the walk began (readings the
 * sensor hub batched while the phone sat still), so the first few steps up a
 * staircase, taken before the step detector reacts, still count. Weather moves
 * pressure too, but only by a fraction of a storey over the length of a walk.
 *
 * Plain Kotlin apart from the altitude formula; timestamps are sensor
 * nanoseconds. Main thread only.
 */
class StairTracker {
    private data class Sample(val ns: Long, val hPa: Float)

    private val samples = ArrayDeque<Sample>()
    private var walkStartNs: Long? = null
    private var baseline: Float? = null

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
    }

    /** Metres climbed (negative = down) since the walk started, or null with no readings yet. */
    fun climbM(): Float? {
        val base = baseline ?: return if (walkStartNs != null && samples.isNotEmpty()) 0f else null
        val recent = samples.takeLast(3).map { it.hPa }.sorted()
        if (recent.isEmpty()) return null
        val now = recent[recent.size / 2]
        val p0 = SensorManager.PRESSURE_STANDARD_ATMOSPHERE
        return SensorManager.getAltitude(p0, now) - SensorManager.getAltitude(p0, base)
    }

    /** Median of the readings in the half minute before [start], or else of the first ones after it. */
    private fun baselineFor(start: Long): Float? {
        val before = samples.filter { it.ns in (start - BEFORE_NS)..start }.map { it.hPa }
        val pick = before.ifEmpty { samples.filter { it.ns > start }.take(3).map { it.hPa } }
        if (pick.isEmpty()) return null
        val sorted = pick.sorted()
        return sorted[sorted.size / 2]
    }

    companion object {
        private const val SECOND = 1_000_000_000L
        private const val KEEP_NS = 120 * SECOND
        private const val BEFORE_NS = 30 * SECOND
        private const val LEAD_NS = 3 * SECOND
        private const val SETTLE_NS = 1 * SECOND
    }
}
