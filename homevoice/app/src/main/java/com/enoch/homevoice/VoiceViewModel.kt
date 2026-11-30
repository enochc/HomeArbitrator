package com.enoch.homevoice

import android.app.Application
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Bundle
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.speech.tts.Voice
import java.util.Locale
import kotlin.math.ceil
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch

enum class Phase { Idle, Listening, Thinking }

/** A text-to-speech voice the user can pick; [name] is the engine's id. */
data class VoiceOption(val name: String, val label: String)

data class Exchange(
    val you: String,
    val reply: String,
    val ok: Boolean,
    val detail: String,
    /** Show "Refresh devices and try again" under this reply. */
    val canRefresh: Boolean = false,
)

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
    /** Replies play at least this loud, as a percent of the phone's media volume. */
    var replyVolume by mutableStateOf(prefs.getInt("reply_volume", 80))
        private set
    /** Chosen text-to-speech voice, or "" for the engine's default. */
    var voiceName by mutableStateOf(prefs.getString("voice", "") ?: "")
        private set
    /** Voices installed for the phone's language, filled in once the engine is up. */
    var voices by mutableStateOf<List<VoiceOption>>(emptyList())
        private set

    var phase by mutableStateOf(Phase.Idle)
        private set
    var partial by mutableStateOf("")
        private set
    /** What to show while waiting on the server: thinking, or refreshing devices. */
    var busyLabel by mutableStateOf(app.getString(R.string.widget_thinking))
        private set
    var level by mutableStateOf(0f)
        private set
    /** True while a reply is being read out, so the widget's card can wait for it. */
    var speaking by mutableStateOf(false)
        private set
    val history = mutableStateListOf<Exchange>()

    private var recognizer: SpeechRecognizer? = null
    private var tts: TextToSpeech? = null
    private var ttsReady = false

    init {
        tts = TextToSpeech(app) { status ->
            ttsReady = status == TextToSpeech.SUCCESS
            if (ttsReady) viewModelScope.launch(Dispatchers.Main) { loadVoices() }
            tts?.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                override fun onStart(utteranceId: String?) {}
                override fun onDone(utteranceId: String?) = doneSpeaking()
                @Deprecated("Deprecated in Java")
                override fun onError(utteranceId: String?) = doneSpeaking()
                override fun onStop(utteranceId: String?, interrupted: Boolean) = doneSpeaking()
            })
        }
    }

    fun saveSettings(url: String, token: String, speak: Boolean, listenOnOpen: Boolean, volume: Int, voice: String) {
        serverUrl = url.trim().ifEmpty { DEFAULT_URL }
        this.token = token.trim()
        speakReplies = speak
        this.listenOnOpen = listenOnOpen
        replyVolume = volume.coerceIn(0, 100)
        voiceName = voice
        applyVoice()
        prefs.edit()
            .putString("url", serverUrl)
            .putString("token", this.token)
            .putBoolean("speak", speak)
            .putBoolean("listen_on_open", listenOnOpen)
            .putInt("reply_volume", replyVolume)
            .putString("voice", voiceName)
            .apply()
    }

    /** Say a sample line with a voice and volume that aren't saved yet. */
    fun testVoice(voice: String, volume: Int) {
        if (!ttsReady) return
        setVoice(voice)
        restoreVoiceAfterSpeaking = true
        play("This is how Home Voice will sound.", volume)
    }

    /** A test sample switched voices; put the saved one back when it finishes. */
    private var restoreVoiceAfterSpeaking = false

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
        widget(getApplication<Application>().getString(R.string.widget_listening))
        r.startListening(intent)
    }

    fun stopListening() {
        recognizer?.stopListening()
    }

    fun cancelListening() {
        recognizer?.cancel()
        partial = ""
        level = 0f
        if (phase == Phase.Listening) {
            phase = Phase.Idle
            widget(lastStatus)
        }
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
        busyLabel = getApplication<Application>().getString(R.string.widget_thinking)
        widget(busyLabel)
        viewModelScope.launch {
            try {
                val r = VoiceApi(serverUrl, token).send(t)
                val detail = buildString {
                    append(r.source.ifEmpty { "?" })
                    if (r.action.isNotEmpty()) append(" · ").append(r.action)
                    if (r.entityId.isNotEmpty()) append(" ").append(r.entityId)
                    append(" · ").append(r.ms).append(" ms")
                }
                history.add(0, Exchange(t, r.say, r.ok, detail, canRefresh = r.canRefresh))
                lastStatus = r.say
                prefs.edit().putString("widget_last", r.say).apply()
                widget(r.say)
                speak(r.say)
            } catch (e: Exception) {
                addError(t, e.message ?: e.javaClass.simpleName)
            } finally {
                phase = Phase.Idle
                partial = ""
            }
        }
    }

    /**
     * The server couldn't match [text] to a device: have it reload its devices
     * from Home Assistant, then send [text] again.
     */
    fun refreshAndRetry(text: String) {
        if (phase != Phase.Idle || token.isBlank()) return
        phase = Phase.Thinking
        partial = text
        busyLabel = getApplication<Application>().getString(R.string.refreshing_devices)
        widget(busyLabel)
        viewModelScope.launch {
            val found = try {
                VoiceApi(serverUrl, token).refresh()
            } catch (e: Exception) {
                phase = Phase.Idle
                partial = ""
                addError("", e.message ?: e.javaClass.simpleName)
                return@launch
            }
            val summary = buildString {
                append("Found ${found.devices} devices")
                if (found.added.isNotEmpty()) append(". New: ").append(found.added.joinToString(", "))
                if (found.removed.isNotEmpty()) append(". Gone: ").append(found.removed.joinToString(", "))
                if (found.added.isEmpty() && found.removed.isEmpty()) append(", no changes")
                append(".")
            }
            history.add(0, Exchange("", summary, true, "refresh"))
            // Straight into the retry, without passing through Idle, so the
            // widget's card doesn't take the pause as "done" and close.
            phase = Phase.Idle
            sendText(text)
        }
    }

    private fun addError(you: String, msg: String) {
        history.add(0, Exchange(you, msg, false, "error"))
        lastStatus = msg
        widget(msg)
        speak(msg)
    }

    private fun speak(text: String) {
        if (speakReplies && ttsReady && text.isNotBlank()) play(text, replyVolume)
    }

    private val audio = app.getSystemService(AudioManager::class.java)
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK)
        .setAudioAttributes(SPEECH)
        .build()
    /** Media volume to put back after a reply, if we raised it. */
    private var restoreVolume: Int? = null

    /**
     * Speak on the media stream, at least [volume] percent of its maximum.
     * Replies used to play at whatever the media volume happened to be, which
     * was easy to miss; now a quiet phone is raised for the reply and put back
     * afterwards. Music playing at the time is ducked rather than mixed in.
     */
    private fun play(text: String, volume: Int) {
        val max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
        val target = ceil(max * volume / 100.0).toInt().coerceIn(0, max)
        val now = audio.getStreamVolume(AudioManager.STREAM_MUSIC)
        if (now < target) {
            if (restoreVolume == null) restoreVolume = now
            runCatching { audio.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0) }
        }
        audio.requestAudioFocus(focus)
        // Set before speaking: the engine's onStart can arrive after the
        // card has already decided there is nothing left to wait for.
        speaking = true
        tts?.speak(text, TextToSpeech.QUEUE_FLUSH, Bundle().apply { putFloat(TextToSpeech.Engine.KEY_PARAM_VOLUME, 1f) }, "reply")
    }

    private fun doneSpeaking() {
        viewModelScope.launch(Dispatchers.Main) {
            speaking = false
            audio.abandonAudioFocusRequest(focus)
            restoreVolume?.let { runCatching { audio.setStreamVolume(AudioManager.STREAM_MUSIC, it, 0) } }
            restoreVolume = null
            if (restoreVoiceAfterSpeaking) {
                restoreVoiceAfterSpeaking = false
                applyVoice()
            }
        }
    }

    private fun loadVoices() {
        val t = tts ?: return
        t.setAudioAttributes(SPEECH)
        val lang = Locale.getDefault().language
        voices = runCatching { t.voices }.getOrNull().orEmpty()
            .filter { it.locale.language == lang && TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED !in it.features }
            .sortedWith(compareBy<Voice>({ it.isNetworkConnectionRequired }, { it.locale.displayCountry }, { it.name }))
            .map { VoiceOption(it.name, label(it)) }
        applyVoice()
    }

    /** "United States, voice iom" from "en-us-x-iom-local", plus a note if it needs the internet. */
    private fun label(v: Voice): String {
        val country = v.locale.displayCountry.ifEmpty { v.locale.displayLanguage }
        val parts = v.name.split('-')
        val x = parts.indexOf("x")
        val id = if (x >= 0 && x + 1 < parts.size) parts[x + 1] else v.name
        return "$country, voice $id" + if (v.isNetworkConnectionRequired) " (online)" else ""
    }

    private fun applyVoice() = setVoice(voiceName)

    private fun setVoice(name: String) {
        val t = tts ?: return
        if (!ttsReady) return
        val v = if (name.isEmpty()) null else runCatching { t.voices }.getOrNull()?.firstOrNull { it.name == name }
        if (v != null) t.voice = v else t.voice = t.defaultVoice ?: return
    }

    /** What the home screen widget shows when nothing is happening. */
    private var lastStatus: String =
        prefs.getString("widget_last", null) ?: app.getString(R.string.widget_idle)

    private fun widget(status: String) = PttWidget.setStatus(getApplication(), status)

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
            widget(lastStatus)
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
            if (text.isBlank()) {
                partial = ""
                widget(lastStatus)
            } else {
                sendText(text)
            }
        }

        override fun onEvent(eventType: Int, params: Bundle?) {}
    }

    override fun onCleared() {
        recognizer?.destroy()
        tts?.shutdown()
    }

    companion object {
        const val DEFAULT_URL = "https://meathandler.ddns.net:8443"
        private val SPEECH: AudioAttributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
            .build()
    }
}
