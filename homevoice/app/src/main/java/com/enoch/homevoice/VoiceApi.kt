package com.enoch.homevoice

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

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

/** What `POST /api/voice/refresh` found. */
data class RefreshResult(val devices: Int, val added: List<String>, val removed: List<String>)

/**
 * Talks to meathandler-server. The phone turns speech into text, and the
 * server runs it through the phrase matcher or the LLM on the EVK, then
 * Home Assistant.
 */
class VoiceApi(private val baseUrl: String, private val token: String) {
    private companion object {
        const val UPDATE_SERVER = "This server doesn't have house facts yet. Update MeatHandler."
    }


    suspend fun send(text: String, room: String? = null): VoiceReply = withContext(Dispatchers.IO) {
        val req = JSONObject().put("text", text)
        if (room != null) req.put("room", room)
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

    /** The house facts file on the server: (text, max characters). */
    suspend fun getFacts(): Pair<String, Int> = withContext(Dispatchers.IO) {
        val j = JSONObject(request("GET", "/api/voice/facts", null, notFound = UPDATE_SERVER))
        j.optString("facts") to j.optInt("max_chars", 4000)
    }

    suspend fun putFacts(text: String): String = withContext(Dispatchers.IO) {
        val j = JSONObject(request("PUT", "/api/voice/facts", JSONObject().put("facts", text).toString(), notFound = UPDATE_SERVER))
        j.optString("facts")
    }

    private fun post(path: String, json: String, notFound: String): String = request("POST", path, json, notFound)

    private fun request(method: String, path: String, json: String?, notFound: String): String {
        val conn = URL(baseUrl.trimEnd('/') + path).openConnection() as HttpURLConnection
        try {
            conn.requestMethod = method
            conn.connectTimeout = 10_000
            // The small model on the EVK can take a while on a cold prompt.
            conn.readTimeout = 100_000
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
                code !in 200..299 -> error("Server said $code: ${body.take(200)}")
            }
            return body
        } finally {
            conn.disconnect()
        }
    }
}
