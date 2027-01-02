package com.enoch.arbitrator

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.TriggerEvent
import android.hardware.TriggerEventListener
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.PowerManager
import android.util.Log
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlin.math.abs

/**
 * Tells the room presence service (through Arbitrator) whether the person carrying this phone is walking, so the
 * room changes quickly while they are and only on a clear lead while they
 * aren't. A phone sitting still between two scanners otherwise flips rooms on
 * a few dB of noise.
 *
 * Uses the step detector (each step, low latency) and the significant motion
 * sensor (a one-shot wake-up trigger that fires when someone starts moving).
 * Both run in the sensor hub, so they cost next to nothing while the phone is
 * still. Nothing is polled: the phone sends one small request when walking
 * starts, one when it has stopped for [STILL_AFTER_MS], and a repeat once a
 * minute during a long walk so the server knows it is still current.
 *
 * Phones with a barometer also report how far they have climbed since the walk
 * started ([StairTracker]), so the server knows whether the stairs were taken
 * and can rule out rooms on the wrong floor. While still, the barometer samples
 * once a second in the sensor hub with batched delivery, which doesn't wake the
 * CPU. A flight of stairs in there starts a walk too, as the step detector can
 * miss one. During a walk it is read live ([liveListener]), so the room upstairs
 * doesn't wait for a batch;
 * an extra report goes out each time the climb changes by half a metre.
 *
 * While walking, a short partial wake lock keeps the CPU awake so step events
 * arrive in real time instead of in a batch after the walk. It is released as
 * soon as the phone is still again, and times out on its own regardless.
 *
 * All state is touched on the main thread: sensor callbacks arrive there, and
 * [start] and [stop] hop there from whatever thread calls them.
 */
class MotionWatcher(
    private val context: Context,
    private val scope: CoroutineScope,
    /** Called on the main thread when walking starts and stops. */
    private val onWalking: (Boolean) -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private val sensors = context.getSystemService(SensorManager::class.java)
    private val power = context.getSystemService(PowerManager::class.java)
    private var stepSensor: Sensor? = null
    private var sigMotion: Sensor? = null
    private var barometer: Sensor? = null
    private val stairs = StairTracker()
    private var lastSentClimb: Float? = null
    /** This walk began with a climb and no steps, from a height we now compare with. */
    private var noSteps = false
    /** Not yet received by the server: these go with each report until one arrives. */
    private var heightBack = false
    private var pressure: List<Pair<Float, Float>> = emptyList()
    private var running = false
    private var moving = false
    private var lastMotionMs = 0L
    private var stillJob: Job? = null
    private var sendJob: Job? = null
    private var lastSentMs = 0L
    private val wakeLock: PowerManager.WakeLock? =
        power?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Arbitrator:walking")?.apply { setReferenceCounted(false) }

    private val stepListener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) = onMotion("step", event.timestamp)
        override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
    }

    private val pressureListener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) {
            stairs.add(event.timestamp, event.values[0])
            if (!moving) {
                val from = stairs.missedClimb()
                if (from != null) {
                    if (stairs.rememberHeight()) noSteps = true
                    pressure = stairs.lastMinute()
                    heightBack = false
                    onMotion("stairs without steps", event.timestamp, from)
                } else {
                    checkHeight(event.timestamp)
                }
                return
            }
            if (checkHeight(event.timestamp)) return
            val climb = stairs.climbM() ?: return
            if (abs(climb - (lastSentClimb ?: 0f)) >= CLIMB_REPORT_M) {
                // Still on the stairs, whether or not the steps are counted.
                keepMoving()
                send(true, "climb", event.timestamp)
            }
        }
        override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
    }

    /** Say so when the phone is back where it was before a climb without steps. */
    private fun checkHeight(eventNs: Long): Boolean {
        if (!stairs.backAtHeight()) return false
        noSteps = false
        heightBack = true
        send(moving, "back at the height from before", eventNs)
        return true
    }

    /**
     * Registered without batching during a walk. The sensor hub then delivers
     * every reading at once, to [pressureListener] too, which keeps its own
     * registration (and the readings from before the walk). Nothing to do here.
     */
    private val liveListener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) {}
        override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
    }

    private val sigListener = object : TriggerEventListener() {
        override fun onTrigger(event: TriggerEvent?) {
            onMotion("significant motion", event?.timestamp ?: SystemClock.elapsedRealtimeNanos())
            // One-shot: arm it again for the next time the phone starts moving.
            if (running) sigMotion?.let { sensors?.requestTriggerSensor(this, it) }
        }
    }

    /** Start watching. Does nothing if already running. */
    fun start() {
        main.post { startOnMain() }
    }

    fun stop() {
        main.post { stopOnMain() }
    }

    /** Pick up a permission granted (or revoked) since [start]. */
    fun restart() {
        main.post {
            stopOnMain()
            startOnMain()
        }
    }

    private fun startOnMain() {
        if (running) return
        val sm = sensors
        val steps = if (hasPermission(context)) {
            sm?.getDefaultSensor(Sensor.TYPE_STEP_DETECTOR, true) ?: sm?.getDefaultSensor(Sensor.TYPE_STEP_DETECTOR)
        } else {
            null
        }
        val sig = sm?.getDefaultSensor(Sensor.TYPE_SIGNIFICANT_MOTION)
        if (sm == null || steps == null) {
            // Without per-step events "still" can't be told apart from "walking
            // slowly", so let the server go by signal strength alone.
            Log.i(TAG, "no step detector (permission ${hasPermission(context)}); motion gate off")
            statusText = if (!hasPermission(context)) "Off (allow Physical activity)" else "Off (no step sensor)"
            send(null, "no step sensor")
            return
        }
        stepSensor = steps
        sigMotion = sig
        running = true
        sm.registerListener(stepListener, steps, SensorManager.SENSOR_DELAY_NORMAL, 0)
        sig?.let { sm.requestTriggerSensor(sigListener, it) }
        barometer = sm.getDefaultSensor(Sensor.TYPE_PRESSURE)?.also {
            sm.registerListener(pressureListener, it, BARO_PERIOD_US, BARO_BATCH_US)
        }
        // Assume still until the first step: an idle phone must not flip rooms.
        moving = false
        statusText = "Still"
        send(false, "started")
        Log.i(
            TAG,
            "watching steps (${if (steps.isWakeUpSensor) "wake-up" else "normal"})" +
                (if (sig != null) " + significant motion" else "") +
                (if (barometer != null) " + barometer" else ""),
        )
    }

    private fun stopOnMain() {
        if (!running) return
        running = false
        sensors?.unregisterListener(stepListener)
        sensors?.unregisterListener(pressureListener)
        sensors?.unregisterListener(liveListener)
        stairs.endWalk()
        noSteps = false
        sigMotion?.let { sensors?.cancelTriggerSensor(sigListener, it) }
        stillJob?.cancel()
        releaseWakeLock()
        if (moving) onWalking(false)
        moving = false
        statusText = "Off"
    }

    /** Count [STILL_AFTER_MS] from now, and stay awake for it. */
    private fun keepMoving() {
        lastMotionMs = SystemClock.elapsedRealtime()
        wakeLock?.let { runCatching { it.acquire(STILL_AFTER_MS + 5_000L) } }
    }

    /** [walkFromNs] is when the walk began, if that was before this event. */
    private fun onMotion(source: String, eventNs: Long, walkFromNs: Long = eventNs) {
        if (!running) return
        keepMoving()
        val now = lastMotionMs
        if (!moving) {
            moving = true
            statusText = "Moving"
            Log.i(TAG, "moving ($source)")
            stairs.startWalk(walkFromNs)
            // Deliver the readings the hub batched while still: they hold the baseline.
            barometer?.let {
                sensors?.flush(pressureListener)
                sensors?.registerListener(liveListener, it, LIVE_PERIOD_US, 0)
            }
            send(true, source, eventNs)
            onWalking(true)
        } else if (now - lastSentMs >= REPEAT_MOVING_MS) {
            send(true, "still walking", eventNs)
        }
        if (stillJob?.isActive != true) {
            stillJob = scope.launch(Dispatchers.Main) {
                while (isActive) {
                    val quietFor = SystemClock.elapsedRealtime() - lastMotionMs
                    if (quietFor >= STILL_AFTER_MS) break
                    delay(STILL_AFTER_MS - quietFor)
                }
                if (running && moving) {
                    moving = false
                    statusText = "Still"
                    send(false, "no steps")
                    sensors?.unregisterListener(liveListener)
                    Log.i(TAG, "still (climbed ${lastSentClimb ?: "?"} m)")
                    stairs.endWalk()
                    noSteps = false
                    onWalking(false)
                }
                releaseWakeLock()
            }
        }
    }

    private fun releaseWakeLock() {
        wakeLock?.let { if (it.isHeld) runCatching { it.release() } }
    }

    /**
     * Send the latest state; a newer state cancels an older one still retrying.
     * [why] and the time of the sensor reading behind it ([eventNs]) go in the
     * server's log, to see where time is lost.
     */
    private fun send(state: Boolean?, why: String, eventNs: Long = SystemClock.elapsedRealtimeNanos()) {
        lastSentMs = SystemClock.elapsedRealtime()
        val climb = if (state != null && barometer != null) stairs.climbM() else null
        lastSentClimb = climb
        if (climb != null && moving) statusText = "Moving (%+.1f m)".format(climb)
        val extra = ClimbNotes(noSteps, heightBack, pressure)
        sendJob?.cancel()
        sendJob = scope.launch(Dispatchers.IO) {
            val api = PresenceApi.from(context) ?: return@launch
            val beacon = BleBeacon.id(context)
            for (attempt in 0 until 3) {
                val ok = runCatching { api.motion(beacon, state, climb, why, (SystemClock.elapsedRealtimeNanos() - eventNs) / 1_000_000, extra) }
                    .onFailure { AppLog.warn(context, TAG, "motion report failed: ${it.message}") }
                    .isSuccess
                if (ok) {
                    main.post {
                        if (extra.heightBack) heightBack = false
                        if (pressure === extra.pressure) pressure = emptyList()
                    }
                    return@launch
                }
                delay(2_000L * (attempt + 1))
            }
        }
    }

    companion object {
        private const val TAG = "ArbitratorMotion"
        /** No step for this long means the person has stopped. Long enough to
         *  cover a pause in a doorway, short enough that the room settles soon
         *  after they sit down. */
        const val STILL_AFTER_MS = 20_000L
        /** Repeat "moving" this often during a long walk (server forgets it after 150 s). */
        const val REPEAT_MOVING_MS = 60_000L
        /** Report again when the climb changes this much. A storey is about 3 m and
         *  the server changes the room at about 1.8 m, so a flight sends five or six
     *  and the room is at most half a metre behind. */
        const val CLIMB_REPORT_M = 0.5f
        private const val BARO_PERIOD_US = 1_000_000
        /** How late a flight without steps is noticed at most, while the phone is awake. */
        private const val BARO_BATCH_US = 2_000_000
        private const val LIVE_PERIOD_US = 250_000

        /** Live state for Settings: "Moving", "Still" or why it is off. */
        @Volatile
        var statusText = "Off"
            internal set

        /** Step detector needs Physical activity permission on Android 10+. */
        fun hasPermission(context: Context): Boolean =
            Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.ACTIVITY_RECOGNITION) == PackageManager.PERMISSION_GRANTED
    }
}
