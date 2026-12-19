package com.enoch.arbitrator

import android.Manifest
import android.app.NativeActivity
import android.content.pm.PackageManager
import android.os.Bundle

/**
 * The whole app is Rust and Slint (crates/arbitrator-app); this activity
 * hosts it. NativeActivity loads libarbitrator_app.so and calls its
 * `android_main`. The methods below are what the Rust side calls through JNI
 * (src/android.rs) for the parts only Android can do: the speech recognizer,
 * the voice, and the Keystore. Rust calls them from its own threads, so
 * anything that touches Android UI or speech hops to the main thread.
 */
class MainActivity : NativeActivity() {

    private lateinit var speech: Speech
    private lateinit var secrets: SecretStore
    /** A listen request waiting on the microphone permission prompt. */
    private var pendingPrompt: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        speech = Speech(this)
        secrets = SecretStore(this)
        super.onCreate(savedInstanceState)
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
                pendingPrompt = prompt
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

    fun saveSecret(blob: String): Boolean = secrets.save(blob)

    /** settings.json changed. The presence services will reread it here. */
    fun prefsChanged() {}

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_MIC) return
        val prompt = pendingPrompt
        pendingPrompt = null
        if (grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
            if (prompt != null) speech.listen()
        } else {
            nativeSpeech(Speech.ERROR, "mic_permission", 0f)
        }
    }

    companion object {
        private const val REQUEST_MIC = 1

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
    }
}
