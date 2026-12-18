package com.enoch.homevoice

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
import android.os.PowerManager
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Tells MeatHandler whether the person carrying this phone is walking, so the
 * room only changes while they are actually moving. A phone sitting still
 * between two scanners otherwise flips rooms on a few dB of noise.
 *
 * Uses the step detector (each step, low latency) and the significant motion
 * sensor (a one-shot wake-up trigger that fires when someone starts moving).
 * Both run in the sensor hub, so they cost next to nothing while the phone is
 * still. Nothing is polled: the phone sends one small request when walking
 * starts, one when it has stopped for [STILL_AFTER_MS], and a repeat once a
 * minute during a long walk so the server knows it is still current.
 *
 * While walking, a short partial wake lock keeps the CPU awake so step events
 * arrive in real time instead of in a batch after the walk. It is released as
 * soon as the phone is still again, and times out on its own regardless.
 *
 * All state is touched on the main thread: sensor callbacks arrive there, and
 * [start] and [stop] hop there from whatever thread calls them.
 */
class MotionWatcher(private val context: Context, private val scope: CoroutineScope) {
    private val main = Handler(Looper.getMainLooper())
    private val sensors = context.getSystemService(SensorManager::class.java)
    private val power = context.getSystemService(PowerManager::class.java)
    private var stepSensor: Sensor? = null
    private var sigMotion: Sensor? = null
    private var running = false
    private var moving = false
    private var lastMotionMs = 0L
    private var stillJob: Job? = null
    private var sendJob: Job? = null
    private var lastSentMs = 0L
    private val wakeLock: PowerManager.WakeLock? =
        power?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "HomeVoice:walking")?.apply { setReferenceCounted(false) }

    private val stepListener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) = onMotion("step")
        override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
    }

    private val sigListener = object : TriggerEventListener() {
        override fun onTrigger(event: TriggerEvent?) {
            onMotion("significant motion")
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
            send(null)
            return
        }
        stepSensor = steps
        sigMotion = sig
        running = true
        sm.registerListener(stepListener, steps, SensorManager.SENSOR_DELAY_NORMAL, 0)
        sig?.let { sm.requestTriggerSensor(sigListener, it) }
        // Assume still until the first step: an idle phone must not flip rooms.
        moving = false
        statusText = "Still"
        send(false)
        Log.i(TAG, "watching steps (${if (steps.isWakeUpSensor) "wake-up" else "normal"})${if (sig != null) " + significant motion" else ""}")
    }

    private fun stopOnMain() {
        if (!running) return
        running = false
        sensors?.unregisterListener(stepListener)
        sigMotion?.let { sensors?.cancelTriggerSensor(sigListener, it) }
        stillJob?.cancel()
        releaseWakeLock()
        moving = false
        statusText = "Off"
    }

    private fun onMotion(source: String) {
        if (!running) return
        val now = System.currentTimeMillis()
        lastMotionMs = now
        wakeLock?.let { runCatching { it.acquire(STILL_AFTER_MS + 5_000L) } }
        if (!moving) {
            moving = true
            statusText = "Moving"
            Log.i(TAG, "moving ($source)")
            send(true)
        } else if (now - lastSentMs >= REPEAT_MOVING_MS) {
            send(true)
        }
        if (stillJob?.isActive != true) {
            stillJob = scope.launch(Dispatchers.Main) {
                while (isActive) {
                    val quietFor = System.currentTimeMillis() - lastMotionMs
                    if (quietFor >= STILL_AFTER_MS) break
                    delay(STILL_AFTER_MS - quietFor)
                }
                if (running && moving) {
                    moving = false
                    statusText = "Still"
                    Log.i(TAG, "still")
                    send(false)
                }
                releaseWakeLock()
            }
        }
    }

    private fun releaseWakeLock() {
        wakeLock?.let { if (it.isHeld) runCatching { it.release() } }
    }

    /** Send the latest state; a newer state cancels an older one still retrying. */
    private fun send(state: Boolean?) {
        lastSentMs = System.currentTimeMillis()
        sendJob?.cancel()
        sendJob = scope.launch(Dispatchers.Main) {
            val prefs = context.getSharedPreferences("homevoice", Context.MODE_PRIVATE)
            val url = prefs.getString("url", VoiceViewModel.DEFAULT_URL) ?: VoiceViewModel.DEFAULT_URL
            val token = prefs.getString("token", "").orEmpty()
            if (token.isBlank()) return@launch
            val api = VoiceApi(url, token)
            val beacon = BleBeacon.id(context)
            for (attempt in 0 until 3) {
                val ok = runCatching { api.reportMotion(beacon, state) }
                    .onFailure { Log.w(TAG, "motion report failed: ${it.message}") }
                    .isSuccess
                if (ok) return@launch
                delay(2_000L * (attempt + 1))
            }
        }
    }

    companion object {
        private const val TAG = "HomeVoiceMotion"
        /** No step for this long means the person has stopped. Long enough to
         *  cover a pause in a doorway, short enough that the room settles soon
         *  after they sit down. */
        const val STILL_AFTER_MS = 20_000L
        /** Repeat "moving" this often during a long walk (server forgets it after 150 s). */
        const val REPEAT_MOVING_MS = 60_000L

        /** Live state for Settings: "Moving", "Still" or why it is off. */
        var statusText by mutableStateOf("Off")
            internal set

        /** Step detector needs Physical activity permission on Android 10+. */
        fun hasPermission(context: Context): Boolean =
            Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.ACTIVITY_RECOGNITION) == PackageManager.PERMISSION_GRANTED
    }
}
