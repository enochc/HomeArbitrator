package com.enoch.arbitrator

import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.speech.tts.Voice
import java.util.Locale
import kotlin.math.ceil

/**
 * The phone's speech recognizer and voice, for push-to-talk. Results go to
 * Rust through [MainActivity.nativeSpeech]. Everything here except
 * [voiceList] runs on the main thread, as SpeechRecognizer requires.
 */
class Speech(private val context: Context) {

    private val main = Handler(Looper.getMainLooper())
    private var recognizer: SpeechRecognizer? = null
    private var tts: TextToSpeech? = null
    @Volatile private var ttsReady = false
    @Volatile private var shutDown = false
    @Volatile private var activeUtterance = 0L
    @Volatile private var voices: List<Pair<String, String>> = emptyList()

    private val audio = context.getSystemService(AudioManager::class.java)
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK)
        .setAudioAttributes(SPEECH)
        .build()
    /** Media volume to put back after a reply, if it was raised for it. */
    private var restoreVolume: Int? = null

    init {
        tts = TextToSpeech(context) { status ->
            if (shutDown) return@TextToSpeech
            ttsReady = status == TextToSpeech.SUCCESS
            if (!ttsReady) return@TextToSpeech
            val t = tts ?: return@TextToSpeech
            t.setAudioAttributes(SPEECH)
            t.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                override fun onStart(utteranceId: String?) {}
                override fun onDone(utteranceId: String?) { main.post { doneSpeaking(utteranceId) } }
                @Deprecated("Deprecated in Java")
                override fun onError(utteranceId: String?) { main.post { doneSpeaking(utteranceId) } }
                override fun onStop(utteranceId: String?, interrupted: Boolean) { main.post { doneSpeaking(utteranceId) } }
            })
            voices = loadVoices()
            MainActivity.nativeVoicesReady()
        }
    }

    fun listen() {
        if (shutDown) return
        if (!SpeechRecognizer.isRecognitionAvailable(context)) {
            MainActivity.nativeSpeech(ERROR, "no_recognizer", 0f)
            return
        }
        tts?.stop()
        val r = recognizer ?: SpeechRecognizer.createSpeechRecognizer(context).also { recognizer = it }
        r.setRecognitionListener(listener)
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
        }
        MainActivity.nativeSpeech(LISTENING, "", 0f)
        r.startListening(intent)
    }

    fun stopListening() {
        recognizer?.stopListening()
    }

    /**
     * Speak on the media stream at no less than [volume] percent of its
     * maximum: a quiet phone is raised for the reply and put back afterwards,
     * and music playing at the time is ducked rather than mixed in.
     */
    fun speak(text: String, voice: String, volume: Int) {
        if (shutDown) return
        val t = tts ?: return
        if (!ttsReady || text.isBlank()) return
        val v = if (voice.isEmpty()) null else runCatching { t.voices }.getOrNull()?.firstOrNull { it.name == voice }
        t.voice = v ?: t.defaultVoice ?: t.voice
        val max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
        val target = ceil(max * volume.coerceIn(0, 100) / 100.0).toInt().coerceIn(0, max)
        val now = audio.getStreamVolume(AudioManager.STREAM_MUSIC)
        if (now < target) {
            if (restoreVolume == null) restoreVolume = now
            runCatching { audio.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0) }
        }
        val id = (++activeUtterance).toString()
        audio.requestAudioFocus(focus)
        if (t.speak(text, TextToSpeech.QUEUE_FLUSH, Bundle(), id) != TextToSpeech.SUCCESS) {
            doneSpeaking(id)
        }
    }

    fun stopSpeaking() {
        tts?.stop()
    }

    /** (id, label) pairs; safe from any thread. */
    fun voiceList(): List<Pair<String, String>> = voices

    fun shutdown() {
        shutDown = true
        ttsReady = false
        main.removeCallbacksAndMessages(null)
        doneSpeaking(null)
        recognizer?.destroy()
        recognizer = null
        tts?.shutdown()
        tts = null
    }

    private fun doneSpeaking(utteranceId: String?) {
        if (utteranceId != null && utteranceId != activeUtterance.toString()) return
        audio.abandonAudioFocusRequest(focus)
        restoreVolume?.let { runCatching { audio.setStreamVolume(AudioManager.STREAM_MUSIC, it, 0) } }
        restoreVolume = null
    }

    /** Installed voices in the phone's language, offline ones first. */
    private fun loadVoices(): List<Pair<String, String>> {
        val t = tts ?: return emptyList()
        val lang = Locale.getDefault().language
        return runCatching { t.voices }.getOrNull().orEmpty()
            .filter { it.locale.language == lang && TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED !in it.features }
            .sortedWith(compareBy<Voice>({ it.isNetworkConnectionRequired }, { it.locale.displayCountry }, { it.name }))
            .map { it.name to label(it) }
    }

    /** "United States, voice iom" from "en-us-x-iom-local", noting voices that need the internet. */
    private fun label(v: Voice): String {
        val country = v.locale.displayCountry.ifEmpty { v.locale.displayLanguage }
        val parts = v.name.split('-')
        val x = parts.indexOf("x")
        val id = if (x >= 0 && x + 1 < parts.size) parts[x + 1] else v.name
        return "$country, voice $id" + if (v.isNetworkConnectionRequired) " (online)" else ""
    }

    private val listener = object : RecognitionListener {
        override fun onReadyForSpeech(params: Bundle?) {}
        override fun onBeginningOfSpeech() {}
        override fun onRmsChanged(rmsdB: Float) {
            // Roughly -2..10 dB in practice; 0..1 for the button's halo.
            MainActivity.nativeSpeech(LEVEL, "", ((rmsdB + 2f) / 12f).coerceIn(0f, 1f))
        }
        override fun onBufferReceived(buffer: ByteArray?) {}
        override fun onEndOfSpeech() {
            MainActivity.nativeSpeech(WORKING, "", 0f)
        }

        override fun onError(error: Int) {
            when (error) {
                // Heard nothing: an empty result, not an error.
                SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT ->
                    MainActivity.nativeSpeech(HEARD, "", 0f)
                SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> MainActivity.nativeSpeech(ERROR, "mic_permission", 0f)
                SpeechRecognizer.ERROR_NETWORK, SpeechRecognizer.ERROR_NETWORK_TIMEOUT ->
                    MainActivity.nativeSpeech(ERROR, "recognizer_network", 0f)
                SpeechRecognizer.ERROR_RECOGNIZER_BUSY -> {
                    recognizer?.cancel()
                    MainActivity.nativeSpeech(ERROR, "recognizer_busy", 0f)
                }
                else -> MainActivity.nativeSpeech(ERROR, "recognizer_error_$error", 0f)
            }
        }

        override fun onPartialResults(partialResults: Bundle?) {
            partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                ?.takeIf { it.isNotBlank() }
                ?.let { MainActivity.nativeSpeech(PARTIAL, it, 0f) }
        }

        override fun onResults(results: Bundle?) {
            val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull().orEmpty()
            MainActivity.nativeSpeech(HEARD, text, 0f)
        }

        override fun onEvent(eventType: Int, params: Bundle?) {}
    }

    companion object {
        // The `kind` values src/android.rs expects.
        const val LISTENING = 0
        const val LEVEL = 1
        const val WORKING = 2
        const val HEARD = 3
        const val ERROR = 4
        const val PARTIAL = 5

        private val SPEECH: AudioAttributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
            .build()
    }
}
