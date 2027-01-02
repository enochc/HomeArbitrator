package com.enoch.arbitrator

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.net.HttpURLConnection
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Hears about this phone's room changes the moment the server decides them.
 *
 * The room only changes while the phone is moving, so this holds one request
 * open to the server ([PresenceApi.watchRoom]) while walking and for
 * [LINGER_MS] after, and nothing at all while the phone is still. It runs only
 * when someone wants to know: room notifications are on, or the app is on
 * screen.
 *
 * [walking] and [sync] are called on the main thread.
 */
class RoomWatcher(private val context: Context, private val scope: CoroutineScope) {
    private var job: Job? = null
    private val inFlight = AtomicReference<HttpURLConnection?>(null)
    @Volatile private var moving = false
    @Volatile private var stoppedMs = 0L
    /** The room last heard from the server; null until the first answer. */
    @Volatile private var room: String? = null

    init {
        active = this
    }

    /** The phone started or stopped moving. */
    fun walking(now: Boolean) {
        if (moving && !now) stoppedMs = SystemClock.elapsedRealtime()
        moving = now
        sync()
    }

    /** Start watching if there is a reason to; the loop ends by itself. */
    fun sync() {
        if (!wanted() || job?.isActive == true) return
        job = scope.launch(Dispatchers.IO) { watch() }
    }

    fun stop() {
        moving = false
        stoppedMs = 0L
        job?.cancel()
        inFlight.getAndSet(null)?.let { runCatching { it.disconnect() } }
        if (active === this) active = null
        // The next watch starts from a fresh answer, not an old room.
        room = null
    }

    private fun wanted(): Boolean {
        val walking = moving || (stoppedMs > 0 && SystemClock.elapsedRealtime() - stoppedMs < LINGER_MS)
        return walking && (onScreen || AppSettings.load(context).roomAlerts)
    }

    private suspend fun CoroutineScope.watch() {
        var failures = 0
        while (isActive && wanted()) {
            val api = PresenceApi.from(context) ?: return
            val known = room
            val answer = runCatching {
                api.watchRoom(BleBeacon.id(context), known, if (moving) HOLD_S else LINGER_HOLD_S) { conn ->
                    inFlight.set(conn)
                    if (!isActive) runCatching { conn.disconnect() }
                }
            }
            inFlight.set(null)
            if (!isActive) return
            val now = answer.getOrElse {
                AppLog.warn(context, TAG, "room watch failed: ${it.message}")
                // An unreachable or older server: try again on the next walk.
                if (++failures >= MAX_FAILURES) return
                delay(2_000L * failures)
                null
            } ?: continue
            failures = 0
            room = now
            if (now == known) continue
            Log.i(TAG, "room: ${now.ifEmpty { "none" }}")
            if (onScreen) runCatching { MainActivity.nativeRoomChanged() }
            // The first answer only says where the phone already was.
            if (known != null && now.isNotEmpty() && AppSettings.load(context).roomAlerts) notify(now)
        }
    }

    private fun notify(room: String) {
        if (!mayNotify(context)) return
        val nm = context.getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            // High importance shows it on screen; silent, since it can come often.
            val ch = NotificationChannel(CHANNEL_ID, "Room changes", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Shows the room you just walked into"
                setSound(null, null)
                enableVibration(false)
                setShowBadge(false)
            }
            nm.createNotificationChannel(ch)
        }
        val open = PendingIntent.getActivity(
            context,
            0,
            Intent(context, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_room)
            .setContentTitle(room)
            .setContentText("You're in this room now")
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setShowWhen(true)
            .setAutoCancel(true)
            .setContentIntent(open)
            .build()
        // One notification, replaced on each move. Permission can go away at any time.
        runCatching { nm.notify(NOTIFICATION_ID, n) }.onFailure { AppLog.warn(context, TAG, "notify failed: ${it.message}") }
    }

    companion object {
        private const val TAG = "ArbitratorRoom"
        private const val CHANNEL_ID = "room_changes"
        private const val NOTIFICATION_ID = 4202
        /** How long the server holds one request with no change. */
        private const val HOLD_S = 50
        private const val LINGER_HOLD_S = 15
        /** A change can still land shortly after the last step. */
        private const val LINGER_MS = 15_000L
        private const val MAX_FAILURES = 3

        /** The app is on screen, so its rooms should follow along. */
        @Volatile
        private var onScreen = false
        /** The running service's watcher, if any. Main thread only. */
        private var active: RoomWatcher? = null

        /** Opened mid-walk, the app starts following the room at once. */
        fun setOnScreen(now: Boolean) {
            onScreen = now
            if (now) active?.sync()
        }

        fun mayNotify(context: Context): Boolean =
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
    }
}
