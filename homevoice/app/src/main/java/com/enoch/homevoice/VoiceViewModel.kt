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
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.flow.collectLatest
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull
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
    /** The room the command was taken to mean, if any. */
    val room: String? = null,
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
    /** Optional person name for per-person Home Assistant sensors (e.g. "Enoch"). */
    var personName by mutableStateOf(prefs.getString("person_name", "") ?: "")
        private set
    /** Broadcast this phone's BLE room presence beacon while connected to Wi-Fi. */
    var bleBeaconEnabled by mutableStateOf(prefs.getBoolean("ble_beacon", true))
        private set
    /** Broadcast 4x/second (faster room changes) instead of the 1x/second low-power default. */
    var bleFastEnabled by mutableStateOf(prefs.getBoolean("ble_fast", false))
        private set

    /** Home Wi-Fi SSID(s) where BLE room presence is allowed to broadcast (blank = any Wi-Fi). */
    var homeSsid by mutableStateOf(prefs.getString("home_ssid", "") ?: "")
        private set
    /** Auto-generated unique ID for this phone's BLE beacon (e.g. "7a3f-19b2"). */
    val beaconId: String = BleBeacon.id(app)
    private val roomStore = RoomStore(app)
    val locator = RoomLocator(app)
    /** Rooms linked to Home Assistant, recognized by Wi-Fi signal fingerprint. */
    var rooms by mutableStateOf(roomStore.load())
        private set
    /** The last room detection or manual selection, shown on screen. */
    var roomGuess by mutableStateOf<RoomGuess?>(null)
        private set
    /** Short-lived room override when the user confirms or picks a room. */
    private var manualRoom: String? = null
    private var manualRoomUntil: Long = 0L
    /** Snapshot before the current scan was saved to any room, so switching rooms on one scan moves it cleanly. */
    private var roomsBeforeCurrentScan: List<Room>? = null
    private var originalGuessForCurrentScan: String? = null
    /** Which room the current scan in [roomGuess] has already been saved to, if any. */
    var scanSavedToRoom by mutableStateOf<String?>(null)
        private set
    /** Diagnostic note from the latest MeatHandler BLE presence check, shown in RoomsDialog. */
    var bleStatus by mutableStateOf("")
        private set

    /** Every Pi scanner's latest reading of this phone, from the last presence check (strongest first). */
    var bleScanners by mutableStateOf<List<BleScannerState>>(emptyList())
        private set
    /** Detection started when listening starts, so it's ready when the words are. */
    private var pendingGuess: Deferred<RoomGuess>? = null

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
        locator.start()
        BleBeacon.sync(app)
        if (token.isNotBlank() && personName.isNotBlank()) {
            viewModelScope.launch {
                runCatching { VoiceApi(serverUrl, token).registerBeacon(beaconId, personName) }
            }
        }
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

    fun saveSettings(
        url: String,
        token: String,
        speak: Boolean,
        listenOnOpen: Boolean,
        volume: Int,
        voice: String,
        person: String = personName,
        bleBeacon: Boolean = bleBeaconEnabled,
        ssid: String = homeSsid,
        bleFast: Boolean = bleFastEnabled,
    ) {
        serverUrl = url.trim().ifEmpty { DEFAULT_URL }
        this.token = token.trim()
        speakReplies = speak
        this.listenOnOpen = listenOnOpen
        replyVolume = volume.coerceIn(0, 100)
        voiceName = voice
        val prevPerson = personName
        personName = person.trim()
        val prevBeacon = bleBeaconEnabled
        bleBeaconEnabled = bleBeacon
        val prevSsid = homeSsid
        val prevFast = bleFastEnabled
        bleFastEnabled = bleFast
        homeSsid = ssid.trim()
        applyVoice()
        prefs.edit()
            .putString("url", serverUrl)
            .putString("token", this.token)
            .putBoolean("speak", speak)
            .putBoolean("listen_on_open", listenOnOpen)
            .putInt("reply_volume", replyVolume)
            .putString("voice", voiceName)
            .putString("person_name", personName)
            .putBoolean("ble_beacon", bleBeaconEnabled)
            .putString("home_ssid", homeSsid)
            .putBoolean("ble_fast", bleFastEnabled)
            .apply()
        if (prevBeacon != bleBeaconEnabled || prevSsid != homeSsid || prevFast != bleFastEnabled) {
            BleBeacon.sync(getApplication())
        }
        if (prevPerson != personName && this.token.isNotBlank()) {
            viewModelScope.launch {
                runCatching { VoiceApi(serverUrl, this@VoiceViewModel.token).registerBeacon(beaconId, personName) }
            }
        }
    }

    /** Nearby devices permission was granted: start the BLE room beacon service. */
    fun onBlePermission() {
        BleBeacon.sync(getApplication())
    }

    /** Say a sample line with the chosen voice and volume. */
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
        pendingGuess = detectRoomAsync()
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
        val guessJob = pendingGuess ?: detectRoomAsync()
        pendingGuess = null
        viewModelScope.launch {
            try {
                // The Wi-Fi node is instant, a Wi-Fi scan about 2 s, a GPS
                // fix can take longer. Don't hold the command up for long.
                val guess = withTimeoutOrNull(4_500) { guessJob.await() } ?: RoomGuess(null, "room check too slow")
                roomGuess = guess
                val r = VoiceApi(serverUrl, token).send(t, guess.room, beaconId, personName)
                val detail = buildString {
                    append(r.source.ifEmpty { "?" })
                    if (r.action.isNotEmpty()) append(" · ").append(r.action)
                    if (r.entityId.isNotEmpty()) append(" ").append(r.entityId)
                    when {
                        r.room != null -> append(" · room ").append(r.room).append(" (").append(guess.how).append(")")
                        guess.room != null -> append(" · in ").append(guess.room).append(", no devices there")
                    }
                    append(" · ").append(r.ms).append(" ms")
                }
                history.add(0, Exchange(t, r.say, r.ok, detail, canRefresh = r.canRefresh, room = r.room))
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
     * Resolve the current room: MeatHandler BLE presence first (from the Pi
     * scanners), falling back to local phone Wi-Fi only if BLE has no room.
     */
    private suspend fun resolveRoom(freshWifi: Boolean = false): RoomGuess {
        if (token.isNotBlank()) {
            val bleResult = runCatching { VoiceApi(serverUrl, token).getPresence(beaconId, personName) }
            val ble = bleResult.getOrNull()
            bleScanners = ble?.scanners.orEmpty()
            if (ble != null) {
                bleGuess(ble)?.let { return it }
                bleStatus = if (ble.scanners.isEmpty()) {
                    "BLE: waiting for Pi scanner to hear this phone ($beaconId) — using Wi-Fi fallback."
                } else {
                    val last = ble.scanners.minBy { it.ageSec }
                    "BLE: last seen in ${last.room} ${last.ageSec}s ago (${last.rssi.toInt()} dBm) — using Wi-Fi fallback."
                }
            } else {
                val err = bleResult.exceptionOrNull()?.message ?: "unreachable"
                bleStatus = "BLE unavailable ($err) — using Wi-Fi fallback."
            }
        } else {
            bleStatus = ""
            bleScanners = emptyList()
        }
        return locator.detect(rooms, freshWifi)
    }

    /** The room from a BLE presence snapshot (also sets [bleStatus]), or null if BLE has no room. */
    private fun bleGuess(ble: PresenceStatus): RoomGuess? {
        val room = ble.room ?: return null
        val active = ble.scanners.firstOrNull { it.room == room }
        val how = if (active != null) "BLE, ${active.rssi.toInt()} dBm" else "BLE"
        val detail = ble.scanners
            .filter { it.fresh }
            .joinToString(", ") { "${it.room} ${it.rssi.toInt()} dBm" }
        bleStatus = if (detail.isNotEmpty()) "BLE active: $detail" else "BLE active: $room"
        return RoomGuess(
            room = room,
            how = how,
            detail = bleStatus,
            fresh = true,
            ageMs = (active?.ageSec ?: 0L) * 1000L,
        )
    }

    /** True while the user's own room pick (from the Rooms dialog) should win. */
    private fun manualRoomActive(): Boolean =
        manualRoom != null && System.currentTimeMillis() < manualRoomUntil

    /**
     * Live room updates while the app is on screen. Call from a coroutine tied to
     * the screen being resumed: it keeps MeatHandler's presence stream open,
     * reconnects after drops, and returns only when cancelled (app backgrounded).
     */
    suspend fun watchPresence() {
        // Reconnect whenever the Rooms view opens or closes, to switch 10 s readings on or off.
        snapshotFlow { liveReadings }.collectLatest { live -> streamPresenceLoop(live) }
    }

    /** True while the Rooms view is open: MeatHandler then also sends readings every 10 s. */
    var liveReadings by mutableStateOf(false)

    private suspend fun streamPresenceLoop(live: Boolean) {
        var backoffMs = 2_000L
        while (true) {
            if (token.isBlank()) return
            val api = VoiceApi(serverUrl, token)
            val result = runCatching {
                api.streamPresence(beaconId, personName, live) { ble ->
                    backoffMs = 2_000L
                    bleScanners = ble.scanners
                    // Don't overwrite a scan in progress or a room the user just picked.
                    if (checkingRoom || manualRoomActive()) return@streamPresence
                    // BLE wins over the Wi-Fi guess, same as resolveRoom; no BLE room keeps the current line.
                    bleGuess(ble)?.let { roomGuess = it }
                }
            }
            result.exceptionOrNull()?.let { if (it is kotlinx.coroutines.CancellationException) throw it }
            delay(backoffMs)
            backoffMs = (backoffMs * 2).coerceAtMost(60_000L)
        }
    }

    private fun detectRoomAsync(): Deferred<RoomGuess> = viewModelScope.async {
        val detected = resolveRoom(freshWifi = false)
        if (detected.how.startsWith("BLE") && detected.room != null) {
            return@async detected
        }
        val picked = manualRoom?.takeIf { System.currentTimeMillis() < manualRoomUntil && rooms.any { r -> r.name == it } }
        if (picked != null && detected.room != picked) {
            detected.copy(room = picked, how = "selected")
        } else {
            detected
        }
    }

    /** True while a room check started by [checkRoom] is running. */
    var checkingRoom by mutableStateOf(false)
        private set

    /** When the room was last checked (millis), for the line under the title. */
    var roomCheckedAt by mutableStateOf<Long?>(null)
        private set

    /** True for a moment after a check finishes, to show a check mark. */
    var roomJustChecked by mutableStateOf(false)
        private set

    /**
     * Run a read-only room scan now. [fresh] asks Android for a new Wi-Fi scan
     * instead of reusing one from the last few seconds and clears any manual
     * override so the live Wi-Fi match (or closest candidate) is shown.
     * Nothing modifies saved room profiles until [confirmOrSelectRoom] is called.
     */
    fun checkRoom(fresh: Boolean = false) {
        if (checkingRoom) return
        if (fresh) {
            manualRoom = null
            manualRoomUntil = 0L
        }
        checkingRoom = true
        roomJustChecked = false
        viewModelScope.launch {
            val started = System.currentTimeMillis()
            try {
                val g = resolveRoom(freshWifi = fresh)
                roomsBeforeCurrentScan = null
                originalGuessForCurrentScan = g.room
                scanSavedToRoom = null
                roomGuess = g
            } finally {
                // Keep the spinner up long enough to see, even when the answer is instant.
                val left = 600 - (System.currentTimeMillis() - started)
                if (left > 0) delay(left)
                roomCheckedAt = System.currentTimeMillis()
                checkingRoom = false
                roomJustChecked = true
                delay(1_500)
                roomJustChecked = false
            }
        }
    }

    /** Location permission was just granted: start watching Wi-Fi and run a scan. */
    fun onLocationPermission() {
        locator.start()
        checkRoom(fresh = true)
    }

    fun addRoom(name: String): String {
        val n = name.trim()
        if (n.isEmpty()) return "Give the room a name."
        if (rooms.any { it.name.equals(n, ignoreCase = true) }) return "$n is already set up."
        saveRooms((rooms + Room(n)).sortedBy { it.name.lowercase() })
        roomsBeforeCurrentScan = roomsBeforeCurrentScan?.let { (it + Room(n)).sortedBy { r -> r.name.lowercase() } }
        return "Added $n."
    }

    fun deleteRoom(name: String) {
        if (manualRoom == name) {
            manualRoom = null
            manualRoomUntil = 0L
        }
        if (scanSavedToRoom == name) scanSavedToRoom = null
        roomsBeforeCurrentScan = roomsBeforeCurrentScan?.filterNot { it.name == name }
        saveRooms(rooms.filterNot { it.name == name })
        if (roomGuess?.room == name) roomGuess = roomGuess?.copy(room = null, how = "removed")
    }

    /**
     * User confirmed the matched/closest room or selected a different room [name]:
     * saves the current scan into [name]'s rolling signal stats (moving it cleanly
     * if they had picked another room on this same scan), explains why the scan
     * didn't match [name] when applicable, and makes [name] the active room.
     */
    fun confirmOrSelectRoom(name: String): WifiMap.Correction {
        val n = name.trim()
        val prev = roomGuess
        if (scanSavedToRoom == n) {
            return WifiMap.Correction(
                rooms = rooms,
                whyWrong = "",
                actionTaken = "Already saved this scan to $n.",
                savedScan = true,
            )
        }
        val base = roomsBeforeCurrentScan ?: rooms.also { roomsBeforeCurrentScan = it }
        val correction = WifiMap.correct(
            rooms = base,
            actualRoom = n,
            guessedRoom = originalGuessForCurrentScan,
            reading = prev?.reading.orEmpty(),
            scanFresh = prev?.fresh == true,
            scanAgeMs = prev?.ageMs ?: Long.MAX_VALUE,
            trustedNetwork = prev?.trustedNetwork == true,
        )
        saveRooms(correction.rooms.sortedBy { it.name.lowercase() })
        if (correction.savedScan) scanSavedToRoom = n
        manualRoom = n
        manualRoomUntil = System.currentTimeMillis() + MANUAL_ROOM_HOLD_MS
        val rematched = prev?.takeIf { it.reading.isNotEmpty() }?.let {
            WifiMap.match(rooms, it.reading, it.trustedNetwork)
        }
        roomGuess = RoomGuess(
            room = n,
            how = if (rematched?.room == n) rematched.how else "confirmed",
            closest = rematched?.closest ?: prev?.closest,
            detail = rematched?.let { WifiMap.describe(it.scores) } ?: prev?.detail.orEmpty(),
            scores = rematched?.scores ?: prev?.scores.orEmpty(),
            reading = prev?.reading.orEmpty(),
            fresh = prev?.fresh == true,
            ageMs = prev?.ageMs ?: Long.MAX_VALUE,
            trustedNetwork = prev?.trustedNetwork == true,
        )
        roomCheckedAt = System.currentTimeMillis()
        return correction
    }

    /** Clear the active room (and undo any save made from the current scan). */
    fun clearCurrentRoom() {
        roomsBeforeCurrentScan?.let { saveRooms(it) }
        scanSavedToRoom = null
        manualRoom = null
        manualRoomUntil = 0L
        roomGuess = roomGuess?.copy(room = null, how = "cleared") ?: RoomGuess(null, "cleared")
        roomCheckedAt = System.currentTimeMillis()
    }

    /** Import any Home Assistant Area names not already in [rooms]. */
    suspend fun syncRoomsFromHa(): String {
        if (token.isBlank()) return "Add the server token in Settings first."
        val haRooms = VoiceApi(serverUrl, token).getRooms()
        if (haRooms.isEmpty()) return "Home Assistant didn't list any areas."
        val existing = rooms.map { it.name.lowercase() }.toSet()
        val added = haRooms.filter { it.lowercase() !in existing }
        if (added.isEmpty()) return "All ${haRooms.size} Home Assistant rooms are already listed."
        val newEntries = added.map { Room(it) }
        saveRooms((rooms + newEntries).sortedBy { it.name.lowercase() })
        roomsBeforeCurrentScan = roomsBeforeCurrentScan?.let { (it + newEntries).sortedBy { r -> r.name.lowercase() } }
        return "Imported ${added.size} room${if (added.size == 1) "" else "s"} from Home Assistant: ${added.joinToString(", ")}."
    }

    /**
     * Save a walk-around Wi-Fi profile for [name]: fold [samples] into its
     * existing stats when [add] is true, or replace its stats when false.
     */
    fun saveMap(name: String, samples: List<Reading>, add: Boolean): String {
        if (samples.size < WifiMap.MIN_SAMPLES) return "Need at least ${WifiMap.MIN_SAMPLES} readings."
        saveRooms(rooms.map { r ->
            if (r.name != name) r else WifiMap.mergeAll(r, samples, keepExisting = add)
        })
        checkRoom(fresh = true)
        return "Updated $name's Wi-Fi profile (${samples.size} walk readings)."
    }

    fun clearMap(name: String) {
        roomsBeforeCurrentScan = roomsBeforeCurrentScan?.map { if (it.name == name) Room(name) else it }
        saveRooms(rooms.map { if (it.name == name) Room(name) else it })
    }

    private fun saveRooms(list: List<Room>) {
        rooms = list
        roomStore.save(list)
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
        locator.stop()
        recognizer?.destroy()
        tts?.shutdown()
    }

    companion object {
        /** From homevoice.serverUrl in local.properties; empty when unset. */
        const val DEFAULT_URL = BuildConfig.DEFAULT_URL
        /** Keep a manually picked room active for 5 minutes unless re-scanned. */
        private const val MANUAL_ROOM_HOLD_MS = 5 * 60_000L
        private val SPEECH: AudioAttributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
            .build()
    }
}
