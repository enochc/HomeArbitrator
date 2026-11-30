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
)

/**
 * Talks to meathandler-server. The phone turns speech into text, and the
 * server runs it through the phrase matcher or the LLM on the EVK, then
 * Home Assistant.
 */
class VoiceApi(private val baseUrl: String, private val token: String) {

    suspend fun send(text: String): VoiceReply = withContext(Dispatchers.IO) {
        val url = URL(baseUrl.trimEnd('/') + "/api/voice")
        val conn = url.openConnection() as HttpURLConnection
        try {
            conn.requestMethod = "POST"
            conn.connectTimeout = 10_000
            // The small model on the EVK can take a while on a cold prompt.
            conn.readTimeout = 100_000
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.setRequestProperty("Authorization", "Bearer $token")
            conn.outputStream.use { it.write(JSONObject().put("text", text).toString().toByteArray()) }

            val code = conn.responseCode
            val body = (if (code in 200..299) conn.inputStream else conn.errorStream)
                ?.bufferedReader()?.use { it.readText() }.orEmpty()
            when {
                code == 401 -> error("Server refused the token (401). Check Settings.")
                code == 404 -> error("Voice is off on the server (404). Set MH_VOICE_TOKEN there.")
                code !in 200..299 -> error("Server said $code: ${body.take(200)}")
            }
            val j = JSONObject(body)
            VoiceReply(
                heard = j.optString("heard", text),
                say = j.optString("say"),
                ok = j.optBoolean("ok"),
                source = j.optString("source"),
                action = j.optString("action"),
                entityId = j.optString("entity_id"),
                ms = j.optLong("ms"),
            )
        } finally {
            conn.disconnect()
        }
    }
}
