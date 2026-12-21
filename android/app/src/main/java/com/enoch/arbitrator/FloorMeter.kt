package com.enoch.arbitrator

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.SystemClock

/**
 * Measures one flight of stairs with the barometer, for a floor's height.
 *
 * [start] at one end of the stairs: the first couple of seconds of readings
 * are the starting height. Walk the stairs, stand still for about half a
 * minute, then [finish]: the readings from the last few seconds are the
 * finishing height, and the difference in metres comes back (negative when
 * the walk went down). Weather moves pressure too, but only by a few
 * centimetres over a minute or two.
 *
 * The barometer needs no permission, and runs only between [start] and
 * [finish] or [cancel]. Called from the Rust UI thread; readings arrive on
 * the main thread, so the samples are shared under a lock.
 */
class FloorMeter(context: Context) : SensorEventListener {
    private val sensors = context.getSystemService(SensorManager::class.java)
    private val barometer: Sensor? = sensors?.getDefaultSensor(Sensor.TYPE_PRESSURE)

    private val lock = Any()
    private val samples = ArrayDeque<Pair<Long, Float>>()
    private var startNs = 0L
    private var running = false

    val available: Boolean get() = barometer != null

    /** Start measuring. False when the phone has no barometer. */
    fun start(): Boolean {
        val sensor = barometer ?: return false
        synchronized(lock) {
            samples.clear()
            startNs = SystemClock.elapsedRealtimeNanos()
            running = true
        }
        sensors?.unregisterListener(this)
        return sensors?.registerListener(this, sensor, SensorManager.SENSOR_DELAY_UI) ?: false
    }

    /** Metres climbed so far, or NaN while the starting height is still being read. */
    fun climb(): Float = synchronized(lock) {
        val base = baseline() ?: return Float.NaN
        val now = median(samples.takeLast(5).map { it.second }) ?: return Float.NaN
        altitude(now) - altitude(base)
    }

    /** Stop and return the climb from the start to the last few seconds, or NaN if there was too little to tell. */
    fun finish(): Float {
        val out = synchronized(lock) {
            val base = baseline()
            val last = samples.lastOrNull()?.first
            val end = if (last == null) null else median(samples.filter { it.first >= last - END_NS }.map { it.second })
            if (base == null || end == null || last!! < startNs + BASELINE_NS + END_NS) Float.NaN
            else altitude(end) - altitude(base)
        }
        cancel()
        return out
    }

    fun cancel() {
        sensors?.unregisterListener(this)
        synchronized(lock) {
            running = false
            samples.clear()
        }
    }

    override fun onSensorChanged(event: SensorEvent) {
        val hPa = event.values.firstOrNull() ?: return
        if (hPa !in 300f..1200f) return
        val ns = SystemClock.elapsedRealtimeNanos()
        synchronized(lock) {
            if (!running) return
            samples.addLast(ns to hPa)
            // Keep the starting readings and a few minutes of the rest.
            while (samples.size > MAX_SAMPLES) samples.removeAt(samples.size / 2)
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}

    /** Median of the first [BASELINE_NS] of readings, once that much has passed. */
    private fun baseline(): Float? {
        val last = samples.lastOrNull()?.first ?: return null
        if (last < startNs + BASELINE_NS) return null
        return median(samples.filter { it.first <= startNs + BASELINE_NS }.map { it.second })
    }

    private fun median(values: List<Float>): Float? {
        if (values.isEmpty()) return null
        val sorted = values.sorted()
        return sorted[sorted.size / 2]
    }

    private fun altitude(hPa: Float) = SensorManager.getAltitude(SensorManager.PRESSURE_STANDARD_ATMOSPHERE, hPa)

    companion object {
        private const val SECOND = 1_000_000_000L
        private const val BASELINE_NS = 2 * SECOND
        private const val END_NS = 8 * SECOND
        private const val MAX_SAMPLES = 4000
    }
}
