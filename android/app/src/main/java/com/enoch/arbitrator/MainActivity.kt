package com.enoch.arbitrator

import android.Manifest
import android.app.AlertDialog
import android.app.NativeActivity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings

/**
 * The whole app is Rust and Slint (crates/arbitrator-app); this activity
 * hosts it. NativeActivity loads libarbitrator_app.so and calls its
 * `android_main`. The methods below are what the Rust side calls through JNI
 * (src/android.rs) for the parts only Android can do: the speech recognizer,
 * the voice, the Keystore, the presence services and the home screen widget.
 * Rust calls them from its own threads, so anything that touches Android UI
 * or speech hops to the main thread.
 */
class MainActivity : NativeActivity() {

    private lateinit var speech: Speech
    private lateinit var secrets: SecretStore
    private lateinit var floorMeter: FloorMeter
    /** A listen request waiting on the microphone permission prompt. */
    private var pendingListen = false
    /** A permission prompt is up. Android refuses a second one until it is answered. */
    private var asking = false
    private val handler = Handler(Looper.getMainLooper())
    private val askForPresence = Runnable { askPresencePermissions() }
    private var lastSsid = ""
    /** Opened from the widget before the Rust side was ready to hear it. */
    @Volatile private var listenOnStart = false

    /** The link of the invite that opened the app, until the Rust side takes it. */
    @Volatile private var inviteOnStart: String? = null
    private var activeDialog: AlertDialog? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        speech = Speech(this)
        secrets = SecretStore(this)
        floorMeter = FloorMeter(this)
        // Android starts the app with its first intent again from the recent apps.
        val again = savedInstanceState != null || (intent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (!again) {
            listenOnStart = intent?.action == ACTION_LISTEN
            inviteOnStart = inviteLink(intent)
        }
        super.onCreate(savedInstanceState)
        lastSsid = AppSettings.load(this).homeSsid
        startPresence()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.action == ACTION_LISTEN && !nativeListenRequested()) {
            listenOnStart = true
        }
        inviteLink(intent)?.let { link ->
            if (!nativeInvite(link)) inviteOnStart = link
        }
    }

    override fun onStart() {
        super.onStart()
        activeActivity = this
        RoomWatcher.setOnScreen(true)
        // Back from Android's settings, maybe with location allowed.
        HomeWatch.sync(this)
        nativePhoneChanged()
        nativeShown(true)
    }

    override fun onStop() {
        if (activeActivity === this) {
            activeActivity = null
            RoomWatcher.setOnScreen(false)
            nativeShown(false)
        }
        super.onStop()
    }

    override fun onDestroy() {
        if (activeActivity === this) activeActivity = null
        activeDialog?.dismiss()
        activeDialog = null
        handler.removeCallbacks(askForPresence)
        floorMeter.cancel()
        speech.shutdown()
        super.onDestroy()
    }

    private fun showDialog(builder: AlertDialog.Builder) {
        if (isFinishing || isDestroyed) return
        activeDialog?.dismiss()
        activeDialog = builder.show()
    }

    // ---------- Called from Rust ----------

    /** Start listening. Asks for the microphone first if needed. */
    fun listen(prompt: String) {
        runOnUiThread {
            if (granted(Manifest.permission.RECORD_AUDIO)) {
                speech.listen()
            } else {
                // With another prompt up, the microphone is asked for after it.
                pendingListen = true
                ask(listOf(Manifest.permission.RECORD_AUDIO), REQUEST_MIC)
            }
        }
    }

    fun stopListening() = runOnUiThread { speech.stopListening() }

    fun speak(text: String, voice: String, volume: Int) = runOnUiThread { speech.speak(text, voice, volume) }

    fun stopSpeaking() = runOnUiThread { speech.stopSpeaking() }

    /** "id\tlabel" per voice; empty until the voice engine is ready. */
    fun voices(): Array<String> = speech.voiceList().map { "${it.first}\t${it.second}" }.toTypedArray()

    fun loadSecret(): String? = secrets.load()

    fun saveSecret(blob: String): Boolean = secrets.save(blob).also { if (it) runOnUiThread { startPresence() } }

    /** settings.json changed: the beacon follows its switches, and a new name is registered. */
    fun prefsChanged() = runOnUiThread {
        BleBeacon.sync(this)
        BleBeacon.register(this)
        HomeWatch.sync(this)
        // The Home Wi-Fi field saves on every keystroke: don't prompt mid-word.
        val ssid = AppSettings.load(this).homeSsid
        handler.removeCallbacks(askForPresence)
        handler.postDelayed(askForPresence, if (ssid == lastSsid) 0L else TYPING_PAUSE_MS)
        lastSsid = ssid
    }

    /** The app was opened from the widget; true once. */
    fun takeListenRequest(): Boolean = listenOnStart.also { listenOnStart = false }

    /** The link of the invite that opened the app; once. */
    fun takeInvite(): String? = inviteOnStart.also { inviteOnStart = null }

    private fun inviteLink(intent: Intent?): String? = intent?.takeIf { it.action == Intent.ACTION_VIEW }?.dataString

    /**
     * Open the phone's messaging app with [text] to [number] written and not
     * sent, which needs no permission. False without such an app.
     */
    fun writeText(number: String, text: String): Boolean = try {
        startActivity(Intent(Intent.ACTION_SENDTO, Uri.fromParts("smsto", number, null)).putExtra("sms_body", text))
        true
    } catch (e: ActivityNotFoundException) {
        false
    }

    /** Show the last reply on the home screen widget. */
    fun widgetStatus(text: String) = PttWidget.setStatus(this, text)

    /** One line for Settings: the beacon, the motion gate, and any permission a feature in use is missing. */
    fun presenceStatus(): String {
        val missing = missingPermissionNames()
        val note = if (missing.isEmpty()) "" else " Not allowed yet: ${missing.joinToString(", ")}."
        val home = HomeWatch.status(this).let { if (it.isEmpty()) "" else " Home and away: $it." }
        return "Beacon: ${BleBeacon.statusText}. Motion: ${MotionWatcher.statusText}.$home$note"
    }

    /** The car picked with [pickCar], "" for none. */
    fun carName(): String = HomeWatch.carName(this)

    /** Pick your car from the Bluetooth devices this phone is paired with. */
    fun pickCar() = runOnUiThread {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !granted(Manifest.permission.BLUETOOTH_CONNECT)) {
            ask(listOf(Manifest.permission.BLUETOOTH_CONNECT), REQUEST_CAR)
            return@runOnUiThread
        }
        val devices = HomeWatch.pairedDevices(this)
        val names = devices.map { it.second } + "No car"
        showDialog(
            AlertDialog.Builder(this)
                .setTitle(if (devices.isEmpty()) "No paired devices. Is Bluetooth on?" else "Which one is your car?")
                .setItems(names.toTypedArray()) { _, i ->
                    HomeWatch.pickCar(this, devices.getOrNull(i))
                    nativePhoneChanged()
                }
                .setNegativeButton("Cancel", null)
        )
    }

    // Measuring a floor's height with the barometer (no permission needed).

    fun floorMeterAvailable(): Boolean = floorMeter.available

    fun floorMeterStart(): Boolean = floorMeter.start()

    fun floorMeterClimb(): Float = floorMeter.climb()

    fun floorMeterFinish(): Float = floorMeter.finish()

    fun floorMeterCancel() = floorMeter.cancel()

    // ---------- Permissions ----------
    //
    // Each permission is asked for when something in use needs it, never
    // ahead of time: the microphone for the first voice command, nearby
    // devices and physical activity once the beacon is on and the app has a
    // server, location once a Home Wi-Fi name is set, notifications once
    // "Tell me when my room changes" is on. Location all the time and physical
    // activity once "Tell when I leave and come home" is on, and nearby
    // devices when a car is picked.

    private fun granted(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    /** Prompt for the ones not granted yet. False if there was nothing to ask, or a prompt is already up. */
    private fun ask(permissions: List<String>, requestCode: Int): Boolean {
        val missing = permissions.filterNot(::granted)
        if (asking || missing.isEmpty()) return false
        asking = true
        requestPermissions(missing.toTypedArray(), requestCode)
        return true
    }

    /** The beacon is on and there is a server for it to report to. */
    private fun presenceInUse(settings: AppSettings) = settings.bleBeacon && Login.load(this) != null

    private fun presencePermissions(settings: AppSettings): List<String> = buildList {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) add(Manifest.permission.BLUETOOTH_ADVERTISE)
        // Steps keep the room steady while you sit still.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) add(Manifest.permission.ACTIVITY_RECOGNITION)
        // Android shares the Wi-Fi name only with precise location, which it
        // wants requested together with approximate.
        if (settings.homeSsids.isNotEmpty() && !BleBeacon.hasFineLocation(this@MainActivity)) {
            add(Manifest.permission.ACCESS_FINE_LOCATION)
            add(Manifest.permission.ACCESS_COARSE_LOCATION)
        }
        if (settings.roomAlerts && !RoomWatcher.mayNotify(this@MainActivity)) add(Manifest.permission.POST_NOTIFICATIONS)
    }

    /**
     * "Allow all the time" location: without it Android hides the Wi-Fi name
     * from the beacon in the background. Android only takes this request on
     * its own, after location is granted, and opens a settings page for it,
     * so say why first, and ask once per Home Wi-Fi name.
     */
    private fun askBackgroundLocation(settings: AppSettings) {
        if (asking || settings.homeSsids.isEmpty()) return
        if (!BleBeacon.hasFineLocation(this) || BleBeacon.hasBackgroundLocation(this)) return
        val prefs = getSharedPreferences("app", MODE_PRIVATE)
        if (prefs.getString(BACKGROUND_ASKED_KEY, null) == settings.homeSsid) return
        prefs.edit().putString(BACKGROUND_ASKED_KEY, settings.homeSsid).apply()
        asking = true
        showDialog(
            AlertDialog.Builder(this)
                .setTitle("Location all the time")
                .setMessage(
                    "The room beacon checks which Wi-Fi you're on so it can pause away from home. " +
                        "Android only shares the Wi-Fi name in the background with location set to " +
                        "\"Allow all the time\". The Wi-Fi name stays on this phone."
                )
                .setPositiveButton("Continue") { _, _ ->
                    requestPermissions(arrayOf(Manifest.permission.ACCESS_BACKGROUND_LOCATION), REQUEST_BACKGROUND_LOCATION)
                }
                .setNegativeButton("Not now") { _, _ -> promptAnswered() }
                .setOnCancelListener { promptAnswered() }
        )
    }

    private fun homeWatchPermissions(): List<String> = buildList {
        // Android wants precise location requested together with approximate.
        if (!BleBeacon.hasFineLocation(this@MainActivity)) {
            add(Manifest.permission.ACCESS_FINE_LOCATION)
            add(Manifest.permission.ACCESS_COARSE_LOCATION)
        }
        // Whether you drive, bike or walk home. It works without.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) add(Manifest.permission.ACTIVITY_RECOGNITION)
    }

    /**
     * What noticing home and away needs, asked for once each time it is
     * turned on: say why, then location, then Android's page for "Allow all
     * the time". False if there was nothing to ask.
     */
    private fun askHomeWatch(settings: AppSettings): Boolean {
        val prefs = getSharedPreferences("app", MODE_PRIVATE)
        if (!settings.homeWatch) {
            prefs.edit().remove(HOME_ASKED_KEY).apply()
            return false
        }
        if (asking || Login.load(this) == null || prefs.getBoolean(HOME_ASKED_KEY, false)) return false
        prefs.edit().putBoolean(HOME_ASKED_KEY, true).apply()
        if (BleBeacon.hasBackgroundLocation(this)) return ask(homeWatchPermissions(), REQUEST_HOME)
        asking = true
        showDialog(
            AlertDialog.Builder(this)
                .setTitle("Location all the time")
                .setMessage(
                    "To notice when you leave home and come back, Android watches a circle around the house, also " +
                        "while the app is closed. That needs location set to \"Allow all the time\".\n\n" +
                        "Only \"left\" or \"came home\" and how you travelled is sent, never where you are."
                )
                .setPositiveButton("Continue") { _, _ ->
                    asking = false
                    if (!ask(homeWatchPermissions(), REQUEST_HOME)) askHomeInBackground()
                }
                .setNegativeButton("Not now") { _, _ -> promptAnswered() }
                .setOnCancelListener { promptAnswered() }
        )
        return true
    }

    /** The last step, on Android's own settings page. */
    private fun askHomeInBackground() {
        when {
            BleBeacon.hasBackgroundLocation(this) -> promptAnswered()
            !BleBeacon.hasFineLocation(this) -> {
                promptAnswered()
                if (!shouldShowRequestPermissionRationale(Manifest.permission.ACCESS_FINE_LOCATION)) openAppSettings()
            }
            else -> {
                asking = true
                requestPermissions(arrayOf(Manifest.permission.ACCESS_BACKGROUND_LOCATION), REQUEST_HOME_BACKGROUND)
            }
        }
    }

    /** Refused before, so Android no longer shows its prompt: the app's page in its settings has the switch. */
    private fun openAppSettings() {
        runCatching { startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null))) }
    }

    /** Short names of what a feature in use needs but isn't allowed, for Settings. */
    private fun missingPermissionNames(): List<String> = buildList {
        val settings = AppSettings.load(this@MainActivity)
        if (!presenceInUse(settings)) return@buildList
        val missing = presencePermissions(settings).filterNot(::granted)
        if (Manifest.permission.BLUETOOTH_ADVERTISE in missing) add("nearby devices")
        if (Manifest.permission.ACTIVITY_RECOGNITION in missing) add("physical activity")
        if (Manifest.permission.POST_NOTIFICATIONS in missing) add("notifications")
        if (Manifest.permission.ACCESS_FINE_LOCATION in missing) {
            add("location")
        } else if (settings.homeSsids.isNotEmpty() && !BleBeacon.hasBackgroundLocation(this@MainActivity)) {
            add("location all the time")
        }
    }

    // ---------- Presence ----------

    /** Start what the settings want, asking for what that needs. */
    private fun startPresence() {
        BleBeacon.sync(this)
        BleBeacon.register(this)
        HomeWatch.sync(this)
        askPresencePermissions()
    }

    private fun askPresencePermissions() {
        val settings = AppSettings.load(this)
        if (presenceInUse(settings) && ask(presencePermissions(settings), REQUEST_PRESENCE)) return
        askNext(settings)
    }

    /** What can only be asked for by itself, one at a time. */
    private fun askNext(settings: AppSettings) {
        if (!askHomeWatch(settings) && presenceInUse(settings)) askBackgroundLocation(settings)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQUEST_MIC) {
            asking = false
            val wanted = pendingListen
            pendingListen = false
            if (!granted(Manifest.permission.RECORD_AUDIO)) {
                nativeSpeech(Speech.ERROR, "mic_permission", 0f)
            } else if (wanted) {
                speech.listen()
            }
            return
        }
        if (requestCode == REQUEST_HOME) {
            asking = false
            askHomeInBackground()
            return
        }
        promptAnswered()
        when (requestCode) {
            REQUEST_PRESENCE -> askNext(AppSettings.load(this))
            REQUEST_CAR -> when {
                granted(permissions.firstOrNull() ?: return) -> pickCar()
                !shouldShowRequestPermissionRationale(permissions[0]) -> openAppSettings()
            }
            REQUEST_HOME_BACKGROUND ->
                if (!BleBeacon.hasBackgroundLocation(this) &&
                    !shouldShowRequestPermissionRationale(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
                ) {
                    openAppSettings()
                }
        }
    }

    /** A presence prompt is done: start what can run, and a voice command that waited gets its turn. */
    private fun promptAnswered() {
        asking = false
        BleBeacon.sync(this)
        HomeWatch.sync(this)
        nativePhoneChanged()
        if (pendingListen) listen("")
    }

    companion object {
        const val ACTION_LISTEN = "com.enoch.arbitrator.LISTEN"
        private const val TYPING_PAUSE_MS = 2_000L
        private const val REQUEST_MIC = 1
        private const val REQUEST_PRESENCE = 2
        private const val REQUEST_BACKGROUND_LOCATION = 3
        private const val REQUEST_HOME = 4
        private const val REQUEST_HOME_BACKGROUND = 5
        private const val REQUEST_CAR = 6
        /** What home and away needs was asked for since it was turned on. */
        private const val HOME_ASKED_KEY = "home_watch_asked"
        /** The Home Wi-Fi name "all the time" location was last asked for. */
        private const val BACKGROUND_ASKED_KEY = "background_location_asked_for"

        init {
            // NativeActivity loads the library with dlopen, which doesn't
            // register these JNI functions; loading it here does. It is the
            // same library, loaded once.
            System.loadLibrary("arbitrator_app")
        }

        /** See src/android.rs for `kind`. */
        @JvmStatic
        external fun nativeSpeech(kind: Int, text: String, level: Float)

        @JvmStatic
        external fun nativeVoicesReady()

        /** This phone's room changed while the app was on screen. */
        @JvmStatic
        external fun nativeRoomChanged()

        /** A permission was answered or a car was picked. */
        @JvmStatic
        external fun nativePhoneChanged()

        /** The app came on screen (true) or left it. */
        @JvmStatic
        external fun nativeShown(shown: Boolean)

        @Volatile private var activeActivity: MainActivity? = null

        /** The widget was tapped while the app was open; true when handled. */
        @JvmStatic
        external fun nativeListenRequested(): Boolean

        /** An invite's link was opened while the app was open; true when handled. */
        @JvmStatic
        external fun nativeInvite(link: String): Boolean
    }
}
