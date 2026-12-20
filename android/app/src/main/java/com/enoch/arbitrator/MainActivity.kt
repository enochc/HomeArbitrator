package com.enoch.arbitrator

import android.Manifest
import android.app.AlertDialog
import android.app.NativeActivity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle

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
    /** A listen request waiting on the microphone permission prompt. */
    private var pendingListen = false
    /** Opened from the widget before the Rust side was ready to hear it. */
    @Volatile private var listenOnStart = false

    override fun onCreate(savedInstanceState: Bundle?) {
        speech = Speech(this)
        secrets = SecretStore(this)
        listenOnStart = intent?.action == ACTION_LISTEN
        super.onCreate(savedInstanceState)
        if (firstLaunch()) askAllPermissions() else syncPresence(askPermissions = true)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.action == ACTION_LISTEN) nativeListenRequested()
    }

    override fun onDestroy() {
        speech.shutdown()
        super.onDestroy()
    }

    // ---------- Called from Rust ----------

    /** Start listening. Asks for the microphone first if needed. */
    fun listen(prompt: String) {
        runOnUiThread {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                speech.listen()
            } else {
                pendingListen = true
                requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), REQUEST_MIC)
            }
        }
    }

    fun stopListening() = runOnUiThread { speech.stopListening() }

    fun speak(text: String, voice: String, volume: Int) = runOnUiThread { speech.speak(text, voice, volume) }

    fun stopSpeaking() = runOnUiThread { speech.stopSpeaking() }

    /** "id\tlabel" per voice; empty until the voice engine is ready. */
    fun voices(): Array<String> = speech.voiceList().map { "${it.first}\t${it.second}" }.toTypedArray()

    fun loadSecret(): String? = secrets.load()

    fun saveSecret(blob: String): Boolean = secrets.save(blob).also { if (it) BleBeacon.register(this) }

    /** settings.json changed: the beacon follows its switches, and a new name is registered. */
    fun prefsChanged() = runOnUiThread { syncPresence(askPermissions = true) }

    /** The app was opened from the widget; true once. */
    fun takeListenRequest(): Boolean = listenOnStart.also { listenOnStart = false }

    /** Show the last reply on the home screen widget. */
    fun widgetStatus(text: String) = PttWidget.setStatus(this, text)

    /** One line for Settings: the beacon, the motion gate, and any permission still missing. */
    fun presenceStatus(): String {
        val missing = missingPermissionNames()
        val note = if (missing.isEmpty()) "" else " Not allowed yet: ${missing.joinToString(", ")}."
        return "Beacon: ${BleBeacon.statusText}. Motion: ${MotionWatcher.statusText}.$note"
    }

    // ---------- Permissions on first launch ----------

    /** True once per install: the first time the app opens. */
    private fun firstLaunch(): Boolean {
        val prefs = getSharedPreferences("app", MODE_PRIVATE)
        if (prefs.getBoolean(ASKED_KEY, false)) return false
        prefs.edit().putBoolean(ASKED_KEY, true).apply()
        return true
    }

    /** Everything the app uses, in one prompt, so nothing waits for Settings. */
    private fun firstRunPermissions(): List<String> = buildList {
        add(Manifest.permission.RECORD_AUDIO)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) add(Manifest.permission.BLUETOOTH_ADVERTISE)
        add(Manifest.permission.ACTIVITY_RECOGNITION)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) add(Manifest.permission.POST_NOTIFICATIONS)
        add(Manifest.permission.ACCESS_FINE_LOCATION)
    }

    private fun granted(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private fun askAllPermissions() {
        val wanted = firstRunPermissions().filterNot(::granted)
        if (wanted.isEmpty()) askBackgroundLocation() else requestPermissions(wanted.toTypedArray(), REQUEST_FIRST_RUN)
    }

    /**
     * "Allow all the time" location, asked on its own after the rest: Android
     * 11 and later only offer it from the app's settings page, so say why
     * first. Without it Android hides the Wi-Fi name from the beacon in the
     * background, and "Home Wi-Fi" can't pause the beacon away from home.
     */
    private fun askBackgroundLocation() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q ||
            !granted(Manifest.permission.ACCESS_FINE_LOCATION) ||
            granted(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
        ) {
            syncPresence(askPermissions = false)
            return
        }
        AlertDialog.Builder(this)
            .setTitle("Location all the time")
            .setMessage(
                "The room beacon checks which Wi-Fi you're on so it can pause away from home. " +
                    "Android only shares the Wi-Fi name in the background with location set to " +
                    "\"Allow all the time\". Nothing is sent anywhere."
            )
            .setPositiveButton("Continue") { _, _ ->
                requestPermissions(arrayOf(Manifest.permission.ACCESS_BACKGROUND_LOCATION), REQUEST_BACKGROUND_LOCATION)
            }
            .setNegativeButton("Not now") { _, _ -> syncPresence(askPermissions = false) }
            .setOnCancelListener { syncPresence(askPermissions = false) }
            .show()
    }

    /** Short names of what the app could use but isn't allowed, for Settings. */
    private fun missingPermissionNames(): List<String> = buildList {
        if (!granted(Manifest.permission.RECORD_AUDIO)) add("microphone")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !granted(Manifest.permission.BLUETOOTH_ADVERTISE)) add("nearby devices")
        if (!granted(Manifest.permission.ACTIVITY_RECOGNITION)) add("physical activity")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !granted(Manifest.permission.POST_NOTIFICATIONS)) add("notifications")
        if (!granted(Manifest.permission.ACCESS_FINE_LOCATION)) {
            add("location")
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && !granted(Manifest.permission.ACCESS_BACKGROUND_LOCATION)) {
            add("location all the time")
        }
    }

    // ---------- Presence ----------

    private fun syncPresence(askPermissions: Boolean) {
        val settings = AppSettings.load(this)
        if (settings.bleBeacon && askPermissions) {
            val wanted = buildList {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) add(Manifest.permission.BLUETOOTH_ADVERTISE)
                // Steps keep the room steady while you sit still.
                add(Manifest.permission.ACTIVITY_RECOGNITION)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) add(Manifest.permission.POST_NOTIFICATIONS)
                // Android shares the Wi-Fi name only with location permission.
                if (settings.homeSsids.isNotEmpty()) add(Manifest.permission.ACCESS_FINE_LOCATION)
            }.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
            if (wanted.isNotEmpty()) {
                requestPermissions(wanted.toTypedArray(), REQUEST_PRESENCE)
                return
            }
        }
        BleBeacon.sync(this)
        BleBeacon.register(this)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        when (requestCode) {
            REQUEST_MIC -> {
                val wanted = pendingListen
                pendingListen = false
                if (grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
                    if (wanted) speech.listen()
                } else {
                    nativeSpeech(Speech.ERROR, "mic_permission", 0f)
                }
            }
            // Whatever was granted, start what can run; Settings shows what's missing.
            REQUEST_PRESENCE -> syncPresence(askPermissions = false)
            REQUEST_FIRST_RUN -> askBackgroundLocation()
            REQUEST_BACKGROUND_LOCATION -> syncPresence(askPermissions = false)
        }
    }

    companion object {
        const val ACTION_LISTEN = "com.enoch.arbitrator.LISTEN"
        private const val REQUEST_MIC = 1
        private const val REQUEST_PRESENCE = 2
        private const val REQUEST_FIRST_RUN = 3
        private const val REQUEST_BACKGROUND_LOCATION = 4
        private const val ASKED_KEY = "permissions_asked_v1"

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

        /** The widget was tapped while the app was open. */
        @JvmStatic
        external fun nativeListenRequested()
    }
}
