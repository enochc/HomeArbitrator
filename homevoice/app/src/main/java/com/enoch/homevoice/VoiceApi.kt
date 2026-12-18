package com.enoch.homevoice

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/** What MeatHandler's POST /api/voice sends back. */
data class VoiceReply(
    val heard: String,
    val say: String,
    val ok: Boolean,
    val source: String,
    val action: String,
    val entityId: String,
    val ms: Long,
    /** The command seemed to be for a device the server doesn't know; offer a refresh. */
    val canRefresh: Boolean,
    /** The room the server applied to the command, if it used one. */
    val room: String?,
)

/**
 * One of HomeVoice's automations in Home Assistant. [same] is whether Home
 * Assistant's copy matches the app's (null when not checked); [lastTriggered]
 * is Home Assistant's ISO time, or null if it never ran.
 */
data class AutomationStatus(
    val installed: Boolean,
    val on: Boolean = false,
    val same: Boolean? = null,
    val lastTriggered: String? = null,
)

/** What `POST /api/voice/refresh` found. */
data class RefreshResult(val devices: Int, val added: List<String>, val removed: List<String>)

/** One Pi BLE scanner's latest report from `GET /api/voice/presence`. */
data class BleScannerState(val room: String, val rssi: Double, val ageSec: Long, val fresh: Boolean)

/** Live BLE room presence from MeatHandler (`GET /api/voice/presence`). */
data class PresenceStatus(
    val room: String?,
    val scanners: List<BleScannerState>,
    val occupants: Map<String, String> = emptyMap(),
)

/**
 * Talks to meathandler-server. The phone turns speech into text, and the
 * server runs it through the phrase matcher or the LLM on the EVK, then
 * Home Assistant.
 */
class VoiceApi(private val baseUrl: String, private val token: String) {
    private companion object {
        const val UPDATE_SERVER = "This server doesn't have house facts yet. Update MeatHandler."
        const val NO_AUTOMATIONS = "This server can't manage automations yet. Update MeatHandler."
        const val NO_ROOMS = "This server can't list Home Assistant rooms yet. Update MeatHandler, or add rooms manually below."
    }

    suspend fun send(
        text: String,
        room: String? = null,
        beacon: String? = null,
        person: String? = null,
    ): VoiceReply = withContext(Dispatchers.IO) {
        val req = JSONObject().put("text", text)
        if (room != null) req.put("room", room)
        if (!beacon.isNullOrBlank()) req.put("beacon", beacon)
        if (!person.isNullOrBlank()) req.put("person", person)
        val body = post("/api/voice", req.toString(), notFound = "Voice is off on the server (404). Set MH_VOICE_TOKEN there.")
        val j = JSONObject(body)
        VoiceReply(
            heard = j.optString("heard", text),
            say = j.optString("say"),
            ok = j.optBoolean("ok"),
            source = j.optString("source"),
            action = j.optString("action"),
            entityId = j.optString("entity_id"),
            ms = j.optLong("ms"),
            canRefresh = j.optBoolean("can_refresh"),
            room = j.optString("room").takeIf { it.isNotEmpty() && it != "null" },
        )
    }

    /**
     * Have the server reload its devices from Home Assistant. Takes up to about
     * a minute when the list changed, because the server also gets the LLM
     * to read the new list before answering.
     */
    suspend fun refresh(): RefreshResult = withContext(Dispatchers.IO) {
        val j = JSONObject(post("/api/voice/refresh", "{}", notFound = "This server can't refresh devices yet. Update MeatHandler."))
        fun names(key: String) = j.optJSONArray(key)?.let { a -> List(a.length()) { a.getString(it) } }.orEmpty()
        RefreshResult(j.optInt("devices"), names("added"), names("removed"))
    }

    /** Home Assistant's configured room (Area) names. */
    suspend fun getRooms(): List<String> = withContext(Dispatchers.IO) {
        val j = JSONObject(request("GET", "/api/voice/rooms", null, notFound = NO_ROOMS))
        j.optJSONArray("rooms")?.let { a -> List(a.length()) { a.getString(it) } }.orEmpty()
    }

    /** Live BLE room presence for [beacon] from MeatHandler's Pi scanners. */
    suspend fun getPresence(beacon: String? = null, person: String? = null): PresenceStatus = withContext(Dispatchers.IO) {
        val params = buildList {
            if (!beacon.isNullOrBlank()) add("beacon=" + URLEncoder.encode(beacon, "UTF-8"))
            if (!person.isNullOrBlank()) add("person=" + URLEncoder.encode(person, "UTF-8"))
        }.joinToString("&")
        val path = "/api/voice/presence" + if (params.isNotEmpty()) "?$params" else ""
        parsePresence(JSONObject(request("GET", path, null, notFound = "Presence endpoint not on server yet (run meathandler-deploy.sh).", timeoutMs = 5_000)))
    }

    /**
     * Live presence while the app is on screen: holds `GET /api/voice/presence/events`
     * open and calls [onEvent] (on the main thread) with each snapshot MeatHandler
     * sends: one at once and one on every room change; with [live] (the Rooms
     * view) also one every 10 s for current signal readings. Returns
     * when the server closes the stream; throws on errors. Cancelling the calling
     * coroutine closes the connection.
     */
    suspend fun streamPresence(beacon: String, person: String?, live: Boolean, onEvent: (PresenceStatus) -> Unit) = coroutineScope {
        val params = buildList {
            add("beacon=" + URLEncoder.encode(beacon, "UTF-8"))
            if (live) add("live=1")
            if (!person.isNullOrBlank()) add("person=" + URLEncoder.encode(person, "UTF-8"))
        }.joinToString("&")
        val conn = URL(baseUrl.trimEnd('/') + "/api/voice/presence/events?" + params).openConnection() as HttpURLConnection
        conn.connectTimeout = 10_000
        // The server sends at least a keep-alive every 25 s; 40 s of silence means the link is gone.
        conn.readTimeout = 40_000
        conn.setRequestProperty("Authorization", "Bearer $token")
        conn.setRequestProperty("Accept", "text/event-stream")
        val reader = async(Dispatchers.IO) {
            val code = conn.responseCode
            when {
                code == 401 -> error("Server refused the token (401). Check Settings.")
                code == 404 -> error("Live presence not on server yet (run meathandler-deploy.sh).")
                code !in 200..299 -> error("Server said $code")
            }
            conn.inputStream.bufferedReader().use { input ->
                val data = StringBuilder()
                while (true) {
                    val line = input.readLine() ?: break
                    when {
                        line.startsWith("data:") -> data.append(line.removePrefix("data:").trimStart())
                        line.isEmpty() && data.isNotEmpty() -> {
                            val status = runCatching { parsePresence(JSONObject(data.toString())) }.getOrNull()
                            data.clear()
                            if (status != null) withContext(Dispatchers.Main) { onEvent(status) }
                        }
                    }
                }
            }
        }
        try {
            reader.await()
        } finally {
            // Unblocks the read when the app leaves the screen.
            conn.disconnect()
        }
    }

    private fun parsePresence(j: JSONObject): PresenceStatus {
        val room = j.optString("room").takeIf { it.isNotEmpty() && it != "null" }
        val scannersObj = j.optJSONObject("scanners")
        val scanners = buildList {
            if (scannersObj != null) {
                scannersObj.keys().forEach { name ->
                    val s = scannersObj.optJSONObject(name) ?: return@forEach
                    add(
                        BleScannerState(
                            room = name,
                            rssi = s.optDouble("rssi", -99.0),
                            ageSec = s.optLong("age_s", 999L),
                            fresh = s.optBoolean("fresh", false),
                        )
                    )
                }
            }
        }.sortedByDescending { it.rssi }
        val occObj = j.optJSONObject("occupants")
        val occupants = buildMap {
            occObj?.keys()?.forEach { k ->
                val v = occObj.optString(k)
                if (v.isNotEmpty()) put(k, v)
            }
        }
        return PresenceStatus(room = room, scanners = scanners, occupants = occupants)
    }

    /** Register this phone's [beacon] ID and [person] name with MeatHandler. */
    suspend fun registerBeacon(beacon: String, person: String) = withContext(Dispatchers.IO) {
        val body = JSONObject().put("beacon", beacon).put("person", person).toString()
        request("POST", "/api/voice/presence/register", body, notFound = "Presence not on server yet.", timeoutMs = 4_000)
    }

    /**
     * Tell MeatHandler whether this phone is moving, so its room only changes
     * while the person walks. `null` means this phone can't tell. [climbM] is
     * metres climbed since the walk started, from the barometer, if it has one.
     */
    suspend fun reportMotion(beacon: String, moving: Boolean?, climbM: Float? = null) = withContext(Dispatchers.IO) {
        val json = JSONObject().put("beacon", beacon).put("moving", moving ?: JSONObject.NULL)
        if (climbM != null) json.put("climb_m", (climbM * 10).toInt() / 10.0)
        val body = json.toString()
        request("POST", "/api/voice/presence/motion", body, notFound = "Motion not on server yet.", timeoutMs = 4_000)
    }

    /** Notify MeatHandler that this phone left home Wi-Fi so its room clears to "away". */
    suspend fun reportAway(beacon: String) = withContext(Dispatchers.IO) {
        val body = JSONObject().put("beacon", beacon).toString()
        request("POST", "/api/voice/presence/away", body, notFound = "Presence not on server yet.", timeoutMs = 5_000)
    }

    /** The house facts file on the server: (text, max characters). */
    suspend fun getFacts(): Pair<String, Int> = withContext(Dispatchers.IO) {
        val j = JSONObject(request("GET", "/api/voice/facts", null, notFound = UPDATE_SERVER))
        j.optString("facts") to j.optInt("max_chars", 4000)
    }

    suspend fun putFacts(text: String): String = withContext(Dispatchers.IO) {
        val j = JSONObject(request("PUT", "/api/voice/facts", JSONObject().put("facts", text).toString(), notFound = UPDATE_SERVER))
        j.optString("facts")
    }

    /** Whether [id] is installed in Home Assistant, on, and the same as [yaml]. */
    suspend fun compareAutomation(id: String, yaml: String): AutomationStatus =
        automation("POST", "$id/compare", JSONObject().put("yaml", yaml).toString())

    /** Install [yaml] as [id], replacing whatever Home Assistant has under that id. */
    suspend fun installAutomation(id: String, yaml: String): AutomationStatus =
        automation("PUT", id, JSONObject().put("yaml", yaml).toString()).copy(same = true)

    suspend fun removeAutomation(id: String): AutomationStatus = automation("DELETE", id, null)

    /** [op] is "on", "off" or "run". */
    suspend fun automationOp(id: String, op: String): AutomationStatus = automation("POST", "$id/$op", null)

    private suspend fun automation(method: String, path: String, json: String?): AutomationStatus = withContext(Dispatchers.IO) {
        val j = JSONObject(request(method, "/api/voice/automations/$path", json, notFound = NO_AUTOMATIONS))
        val state = j.optJSONObject("state")
        AutomationStatus(
            installed = j.optBoolean("installed"),
            on = state?.optBoolean("on") ?: false,
            same = if (j.has("same")) j.optBoolean("same") else null,
            lastTriggered = state?.optString("last_triggered")?.takeIf { it.isNotEmpty() && it != "null" },
        )
    }

    private fun post(path: String, json: String, notFound: String): String = request("POST", path, json, notFound)

    private fun request(method: String, path: String, json: String?, notFound: String, timeoutMs: Int? = null): String {
        val conn = URL(baseUrl.trimEnd('/') + path).openConnection() as HttpURLConnection
        try {
            conn.requestMethod = method
            conn.connectTimeout = timeoutMs ?: 10_000
            // The small model on the EVK can take a while on a cold prompt.
            conn.readTimeout = timeoutMs ?: 100_000
            conn.setRequestProperty("Authorization", "Bearer $token")
            if (json != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(json.toByteArray()) }
            }

            val code = conn.responseCode
            val body = (if (code in 200..299) conn.inputStream else conn.errorStream)
                ?.bufferedReader()?.use { it.readText() }.orEmpty()
            when {
                code == 401 -> error("Server refused the token (401). Check Settings.")
                code == 404 -> error(notFound)
                code !in 200..299 -> {
                    // MeatHandler explains most failures in {"error": "..."}.
                    val why = runCatching { JSONObject(body).optString("error") }.getOrNull().orEmpty()
                    error(why.ifEmpty { "Server said $code: ${body.take(200)}" })
                }
            }
            return body
        } finally {
            conn.disconnect()
        }
    }
}
