package com.enoch.homevoice

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.speech.tts.TextToSpeech
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.launch

enum class Phase { Idle, Listening, Thinking }

data class Exchange(val you: String, val reply: String, val ok: Boolean, val detail: String)

class VoiceViewModel(app: Application) : AndroidViewModel(app) {
    private val prefs = app.getSharedPreferences("homevoice", Context.MODE_PRIVATE)

    var serverUrl by mutableStateOf(prefs.getString("url", DEFAULT_URL) ?: DEFAULT_URL)
        private set
    var token by mutableStateOf(prefs.getString("token", "") ?: "")
        private set
    var speakReplies by mutableStateOf(prefs.getBoolean("speak", true))
        private set
    var listenOnOpen by mutableStateOf(prefs.getBoolean("listen_on_open", true))
        private set

    var phase by mutableStateOf(Phase.Idle)
        private set
    var partial by mutableStateOf("")
        private set
    var level by mutableStateOf(0f)
        private set
    val history = mutableStateListOf<Exchange>()

    private var recognizer: SpeechRecognizer? = null
    private var tts: TextToSpeech? = null
    private var ttsReady = false

    init {
        tts = TextToSpeech(app) { status -> ttsReady = status == TextToSpeech.SUCCESS }
    }

    fun saveSettings(url: String, token: String, speak: Boolean, listenOnOpen: Boolean) {
        serverUrl = url.trim().ifEmpty { DEFAULT_URL }
        this.token = token.trim()
        speakReplies = speak
        this.listenOnOpen = listenOnOpen
        prefs.edit()
            .putString("url", serverUrl)
            .putString("token", this.token)
            .putBoolean("speak", speak)
            .putBoolean("listen_on_open", listenOnOpen)
            .apply()
    }

    /** Must be called on the main thread (SpeechRecognizer requires it). */
    fun startListening(context: Context) {
        if (phase != Phase.Idle) return
        if (!SpeechRecognizer.isRecognitionAvailable(context)) {
            addError("", "No speech recognizer on this phone. Install or enable Google's speech services.")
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
        partial = ""
        phase = Phase.Listening
        r.startListening(intent)
    }

    fun stopListening() {
        recognizer?.stopListening()
    }

    fun cancelListening() {
        recognizer?.cancel()
        partial = ""
        level = 0f
        if (phase == Phase.Listening) phase = Phase.Idle
    }

    fun sendText(text: String) {
        val t = text.trim()
        if (t.isEmpty() || phase == Phase.Thinking) return
        if (token.isBlank()) {
            addError(t, "Add the server token in Settings first.")
            return
        }
        phase = Phase.Thinking
        partial = t
        viewModelScope.launch {
            try {
                val r = VoiceApi(serverUrl, token).send(t)
                val detail = buildString {
                    append(r.source.ifEmpty { "?" })
                    if (r.action.isNotEmpty()) append(" · ").append(r.action)
                    if (r.entityId.isNotEmpty()) append(" ").append(r.entityId)
                    append(" · ").append(r.ms).append(" ms")
                }
                history.add(0, Exchange(t, r.say, r.ok, detail))
                speak(r.say)
            } catch (e: Exception) {
                addError(t, e.message ?: e.javaClass.simpleName)
            } finally {
                phase = Phase.Idle
                partial = ""
            }
        }
    }

    private fun addError(you: String, msg: String) {
        history.add(0, Exchange(you, msg, false, "error"))
        speak(msg)
    }

    private fun speak(text: String) {
        if (speakReplies && ttsReady && text.isNotBlank()) {
            tts?.speak(text, TextToSpeech.QUEUE_FLUSH, null, "reply")
        }
    }

    private val listener = object : RecognitionListener {
        override fun onReadyForSpeech(params: Bundle?) {}
        override fun onBeginningOfSpeech() {}
        override fun onRmsChanged(rmsdB: Float) {
            // Roughly -2..10 dB in practice; map to 0..1 for the button pulse.
            level = ((rmsdB + 2f) / 12f).coerceIn(0f, 1f)
        }
        override fun onBufferReceived(buffer: ByteArray?) {}
        override fun onEndOfSpeech() {
            level = 0f
        }

        override fun onError(error: Int) {
            level = 0f
            phase = Phase.Idle
            partial = ""
            val msg = when (error) {
                SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> null // heard nothing; just stop
                SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "Microphone permission is off."
                SpeechRecognizer.ERROR_NETWORK, SpeechRecognizer.ERROR_NETWORK_TIMEOUT -> "Speech recognizer has no network."
                SpeechRecognizer.ERROR_RECOGNIZER_BUSY -> "Speech recognizer is busy, try again."
                else -> "Speech recognizer error $error."
            }
            if (msg != null) history.add(0, Exchange("", msg, false, "speech"))
        }

        override fun onPartialResults(partialResults: Bundle?) {
            partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
                ?.firstOrNull()?.let { partial = it }
        }

        override fun onResults(results: Bundle?) {
            level = 0f
            val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull().orEmpty()
            phase = Phase.Idle
            if (text.isBlank()) partial = "" else sendText(text)
        }

        override fun onEvent(eventType: Int, params: Bundle?) {}
    }

    override fun onCleared() {
        recognizer?.destroy()
        tts?.shutdown()
    }

    companion object {
        const val DEFAULT_URL = "https://meathandler.ddns.net:8443"
    }
}
