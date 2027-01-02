package com.enoch.arbitrator

import android.Manifest
import android.annotation.SuppressLint
import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.os.Build
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import com.google.android.gms.location.ActivityRecognition
import com.google.android.gms.location.ActivityTransition
import com.google.android.gms.location.ActivityTransitionRequest
import com.google.android.gms.location.ActivityTransitionResult
import com.google.android.gms.location.DetectedActivity
import com.google.android.gms.location.Geofence
import com.google.android.gms.location.GeofencingEvent
import com.google.android.gms.location.GeofencingRequest
import com.google.android.gms.location.LocationServices
import java.util.concurrent.Executors

/**
 * Notices when this phone leaves home and comes back, and tells the server
 * only that, plus how it came: driving, biking or walking, and whether it was
 * connected to the car picked in Settings.
 *
 * Android watches a circle around home and wakes the app when the phone
 * crosses it. The app never reads a location itself. The circle comes from the
 * server and stays on this phone. Joining the home Wi-Fi named in Settings
 * counts as coming home too, which is often sooner. How the phone travels is
 * only followed while it is away.
 *
 * A move is sent once, in a job that waits for a network and tries again when
 * the server can't take it. It only ever sends the latest one, so leaving and
 * coming back while the server was down sends nothing.
 */
object HomeWatch {
    const val ACTION_CIRCLE = "com.enoch.arbitrator.CIRCLE"
    const val ACTION_TRAVEL = "com.enoch.arbitrator.TRAVEL"
    private const val TAG = "ArbitratorHome"
    private const val JOB_ID = 4301
    /** Android advises 100 to 150 m at the least. Larger is noticed sooner on the way home. */
    private const val MIN_RADIUS_M = 150.0
    private const val RETRY_MS = 15_000L
    /** A name being typed isn't the name yet. */
    private const val NAME_PAUSE_MS = 30_000L

    // Kept in "home_watch", on this phone only.
    /** Whose phone the server knows this as, "" when it isn't watching. */
    private const val WATCHING = "watching"
    private const val LAT = "lat"
    private const val LON = "lon"
    private const val RADIUS = "radius"
    /** What the server was told last, and what is true now. */
    private const val SAID = "said"
    private const val HOME = "home"
    private const val TRIP = "trip"
    private const val CAR = "car"
    private const val CAR_NAME = "car_name"

    /** One at a time, off the main thread. */
    private val worker = Executors.newSingleThreadExecutor()
    private val lock = Any()
    /** The last one, and when. Guarded by [lock]. */
    private var arrival: Pair<Arrival, Long>? = null
    @Volatile private var circleSet = false
    @Volatile private var trouble = ""

    private fun prefs(context: Context): SharedPreferences = context.getSharedPreferences("home_watch", Context.MODE_PRIVATE)

    /** "" when it is off. */
    fun status(context: Context): String = when {
        !AppSettings.load(context).homeWatch -> ""
        AppSettings.load(context).personName.isEmpty() -> "needs your name"
        !BleBeacon.hasBackgroundLocation(context) -> "needs location set to \"Allow all the time\""
        trouble.isNotEmpty() -> trouble
        prefs(context).getString(WATCHING, "").isNullOrEmpty() -> "waiting for the server"
        else -> "on"
    }

    /**
     * Follow the settings: start, stop, or carry on. [again] when Android may
     * have forgotten the circle.
     */
    fun sync(context: Context, again: Boolean = false) {
        val app = context.applicationContext
        worker.execute {
            val wanted = wantedAs(app)
            val now = prefs(app).getString(WATCHING, "").orEmpty()
            when {
                wanted.isNotEmpty() && !BleBeacon.hasBackgroundLocation(app) -> Unit
                wanted != now -> schedule(app, if (wanted.isNotEmpty() && now.isNotEmpty()) NAME_PAUSE_MS else 0)
                wanted.isNotEmpty() -> {
                    if (again || !circleSet) watchCircle(app)
                    if (unsaid(prefs(app)) != null) schedule(app)
                }
            }
        }
    }

    private fun wantedAs(context: Context): String {
        val settings = AppSettings.load(context)
        if (!settings.homeWatch || settings.personName.isEmpty() || Login.load(context) == null) return ""
        return "${BleBeacon.id(context)}/${settings.personName}"
    }

    private fun unsaid(p: SharedPreferences): Boolean? {
        if (!p.contains(HOME)) return null
        val home = p.getBoolean(HOME, false)
        return home.takeIf { !p.contains(SAID) || p.getBoolean(SAID, false) != home }
    }

    /** The phone left home or came back. */
    fun moved(context: Context, home: Boolean) {
        val app = context.applicationContext
        val p = prefs(app)
        synchronized(lock) {
            if (p.getString(WATCHING, "").isNullOrEmpty()) return
            if (p.contains(HOME) && p.getBoolean(HOME, false) == home) return
            val now = SystemClock.elapsedRealtime()
            val cur = trip(p, app)
            arrival = if (home) cur.arrival(now, p.contains(CAR)) to now else null
            // Reset travel state across trip boundaries so a stale ride doesn't carry over.
            val reset = cur.clearTravel().save(boot(app))
            p.edit().putBoolean(HOME, home).putString(TRIP, reset).apply()
        }
        Log.i(TAG, if (home) "came home" else "left home")
        followTravel(app, !home)
        schedule(app)
    }

    private fun boot(context: Context) = Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT, 0)

    private fun trip(p: SharedPreferences, context: Context) = Trip.load(p.getString(TRIP, null), boot(context))

    private fun note(context: Context, change: (Trip) -> Trip) {
        val p = prefs(context)
        synchronized(lock) { p.edit().putString(TRIP, change(trip(p, context)).save(boot(context))).apply() }
    }

    // ---------- Telling the server ----------

    private fun schedule(context: Context, delayMs: Long = 0) {
        val jobs = context.getSystemService(JobScheduler::class.java)
        fun job(expedited: Boolean) = JobInfo.Builder(JOB_ID, ComponentName(context, HomeWatchJob::class.java))
            .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            .setBackoffCriteria(RETRY_MS, JobInfo.BACKOFF_POLICY_LINEAR)
            .apply {
                if (delayMs > 0) setMinimumLatency(delayMs)
                if (expedited && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) setExpedited(true)
            }
            .build()
        // Refused once the app has had its share of urgent jobs.
        if (delayMs > 0 || jobs.schedule(job(true)) != JobScheduler.RESULT_SUCCESS) jobs.schedule(job(false))
    }

    /** What the job does. [done] gets true when it has to try again. */
    internal fun work(context: Context, done: (Boolean) -> Unit) {
        val app = context.applicationContext
        worker.execute {
            val again = runCatching { tell(app) }
                .onFailure { AppLog.warn(app, TAG, "not told yet: ${it.message}") }
                .getOrDefault(true)
            done(again)
        }
    }

    private fun tell(app: Context): Boolean {
        val p = prefs(app)
        val api = PresenceApi.from(app)
        val beacon = BleBeacon.id(app)
        val wanted = wantedAs(app)
        if (wanted != p.getString(WATCHING, "")) {
            if (wanted.isEmpty()) {
                // Stop local geofence and activity tracking first so turning off works offline too.
                runCatching { LocationServices.getGeofencingClient(app).removeGeofences(pending(app, ACTION_CIRCLE)) }
                followTravel(app, false)
                // Turned on again before the server heard of this, it has to be set again.
                circleSet = false
                try {
                    api?.homeWatch(beacon, false)
                } catch (e: PresenceApi.HttpError) {
                    if (e.code in 400..499) {
                        Log.i(TAG, "homeWatch off ignored by server (${e.code})")
                    } else {
                        throw e
                    }
                }
                stop(app)
                return false
            }
            if (!BleBeacon.hasBackgroundLocation(app) || api == null) return false
            try {
                api.register(beacon, AppSettings.load(app).personName)
                val circle = api.homeWatch(beacon, true) ?: return true
                p.edit()
                    .putString(WATCHING, wanted)
                    .putString(LAT, circle.lat.toString())
                    .putString(LON, circle.lon.toString())
                    .putString(RADIUS, circle.radiusM.toString())
                    // It may be new there, so it hears where things stand.
                    .remove(SAID)
                    .apply()
                trouble = ""
            } catch (e: PresenceApi.HttpError) {
                trouble = if (e.code == 404) "the server can't do this" else "the server didn't take it (${e.code}), trying again"
                // Asking again won't change that. The next time the app opens will.
                if (e.code == 404) return false
                throw e
            }
            watchCircle(app)
        }
        while (true) {
            val home = unsaid(p) ?: return false
            // How someone came home only means something right then: a door must
            // not open because the server was reached much later.
            val how = synchronized(lock) { arrival }?.takeIf { home && Trip.justNow(it.second, SystemClock.elapsedRealtime()) }?.first
            try {
                (api ?: return false).moved(beacon, home, how)
            } catch (e: PresenceApi.HttpError) {
                // The server forgot whose phone this is.
                if (e.code == 404) p.edit().putString(WATCHING, "").apply()
                throw e
            }
            p.edit().putBoolean(SAID, home).apply()
        }
    }

    private fun stop(app: Context) {
        runCatching { LocationServices.getGeofencingClient(app).removeGeofences(pending(app, ACTION_CIRCLE)) }
        followTravel(app, false)
        circleSet = false
        trouble = ""
        prefs(app).edit().remove(WATCHING).remove(LAT).remove(LON).remove(RADIUS).remove(SAID).remove(HOME).remove(TRIP).apply()
    }

    // ---------- Android's watch ----------

    /** Google Play services adds what happened to the intent, so it has to be changeable. */
    private fun pending(context: Context, action: String): PendingIntent {
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or
            (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0)
        return PendingIntent.getBroadcast(context, 0, Intent(context, HomeWatchReceiver::class.java).setAction(action), flags)
    }

    /** Android answers right away with inside or outside, so a move it missed is caught up on. */
    @SuppressLint("MissingPermission")
    private fun watchCircle(app: Context) {
        val p = prefs(app)
        val lat = p.getString(LAT, null)?.toDoubleOrNull() ?: return
        val lon = p.getString(LON, null)?.toDoubleOrNull() ?: return
        val radius = maxOf(p.getString(RADIUS, null)?.toDoubleOrNull() ?: 0.0, MIN_RADIUS_M)
        val home = Geofence.Builder()
            .setRequestId("home")
            .setCircularRegion(lat, lon, radius.toFloat())
            .setExpirationDuration(Geofence.NEVER_EXPIRE)
            .setTransitionTypes(Geofence.GEOFENCE_TRANSITION_ENTER or Geofence.GEOFENCE_TRANSITION_EXIT)
            .build()
        val request = GeofencingRequest.Builder()
            .setInitialTrigger(GeofencingRequest.INITIAL_TRIGGER_ENTER or GeofencingRequest.INITIAL_TRIGGER_EXIT)
            .addGeofence(home)
            .build()
        circleSet = true
        runCatching {
            LocationServices.getGeofencingClient(app).addGeofences(request, pending(app, ACTION_CIRCLE))
                .addOnSuccessListener { trouble = "" }
                .addOnFailureListener { circleFailed(app, "${it.message}") }
        }.onFailure { circleFailed(app, "${it.message}") }
        // The app was restarted while away.
        if (p.contains(HOME) && !p.getBoolean(HOME, false)) followTravel(app, true)
    }

    private fun circleFailed(app: Context, why: String) {
        AppLog.warn(app, TAG, "can't watch home: $why")
        circleSet = false
        trouble = "Android can't watch home right now, check that Location is on"
    }

    @SuppressLint("MissingPermission")
    private fun followTravel(app: Context, on: Boolean) {
        val client = ActivityRecognition.getClient(app)
        val intent = pending(app, ACTION_TRAVEL)
        if (!on) {
            runCatching { client.removeActivityTransitionUpdates(intent) }
            return
        }
        val allowed = Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
            ContextCompat.checkSelfPermission(app, Manifest.permission.ACTIVITY_RECOGNITION) == PackageManager.PERMISSION_GRANTED
        if (!allowed) return
        val both = listOf(ActivityTransition.ACTIVITY_TRANSITION_ENTER, ActivityTransition.ACTIVITY_TRANSITION_EXIT)
        val transitions = TRAVEL.keys.flatMap { type ->
            both.map { ActivityTransition.Builder().setActivityType(type).setActivityTransition(it).build() }
        }
        runCatching {
            client.requestActivityTransitionUpdates(ActivityTransitionRequest(transitions), intent)
                .addOnFailureListener { AppLog.warn(app, TAG, "can't tell how this phone travels: ${it.message}") }
        }
    }

    private val TRAVEL = mapOf(
        DetectedActivity.IN_VEHICLE to Trip.DRIVING,
        DetectedActivity.ON_BICYCLE to Trip.BIKING,
        DetectedActivity.WALKING to Trip.WALKING,
        DetectedActivity.RUNNING to Trip.WALKING,
    )

    internal fun crossed(context: Context, intent: Intent) {
        val event = GeofencingEvent.fromIntent(intent) ?: return
        if (event.hasError()) {
            circleFailed(context, "error ${event.errorCode}")
            return
        }
        when (event.geofenceTransition) {
            Geofence.GEOFENCE_TRANSITION_ENTER -> moved(context, true)
            Geofence.GEOFENCE_TRANSITION_EXIT -> moved(context, false)
        }
    }

    internal fun travelled(context: Context, intent: Intent) {
        val events = ActivityTransitionResult.extractResult(intent)?.transitionEvents ?: return
        note(context) {
            events.fold(it) { trip, e ->
                val activity = TRAVEL[e.activityType] ?: return@fold trip
                val at = e.elapsedRealTimeNanos / 1_000_000
                if (e.transitionType == ActivityTransition.ACTIVITY_TRANSITION_ENTER) trip.started(activity, at) else trip.ended(activity, at)
            }
        }
    }

    // ---------- The car ----------

    fun carName(context: Context): String = prefs(context).getString(CAR_NAME, "").orEmpty()

    /** Bluetooth devices this phone is paired with, as address and name. Needs the Nearby devices permission. */
    @SuppressLint("MissingPermission")
    fun pairedDevices(context: Context): List<Pair<String, String>> = runCatching {
        context.getSystemService(BluetoothManager::class.java)?.adapter?.bondedDevices.orEmpty()
            .map { it.address to (it.name ?: it.address) }
            .sortedBy { it.second.lowercase() }
    }.getOrDefault(emptyList())

    /** null: no car. It stays on this phone. */
    fun pickCar(context: Context, car: Pair<String, String>?) {
        prefs(context).edit().putString(CAR, car?.first).putString(CAR_NAME, car?.second).apply()
        note(context) { it.copy(carConnected = false, carLeft = null) }
    }

    internal fun carSeen(context: Context, address: String, connected: Boolean) {
        if (address != prefs(context).getString(CAR, null)) return
        note(context) { it.car(connected, SystemClock.elapsedRealtime()) }
    }
}

/** Sends what the server doesn't know yet. */
class HomeWatchJob : JobService() {
    override fun onStartJob(params: JobParameters): Boolean {
        HomeWatch.work(this) { again -> jobFinished(params, again) }
        return true
    }

    /** Android wants it to end, such as when the network is gone: try again. */
    override fun onStopJob(params: JobParameters): Boolean = true
}

class HomeWatchReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            HomeWatch.ACTION_CIRCLE -> HomeWatch.crossed(context, intent)
            HomeWatch.ACTION_TRAVEL -> HomeWatch.travelled(context, intent)
        }
    }
}

class CarReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val connected = when (intent.action) {
            BluetoothDevice.ACTION_ACL_CONNECTED -> true
            BluetoothDevice.ACTION_ACL_DISCONNECTED -> false
            else -> return
        }
        val device = IntentCompat.getParcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java) ?: return
        HomeWatch.carSeen(context, device.address, connected)
    }
}
