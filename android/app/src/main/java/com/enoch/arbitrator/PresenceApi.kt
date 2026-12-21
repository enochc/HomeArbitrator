package com.enoch.arbitrator

import android.content.Context
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URI

/**
 * The phone's presence reports to Arbitrator, which passes them on to the
 * room presence service. Uses the app's one Arbitrator token. Blocking: call
 * from a background thread.
 */
class PresenceApi(private val login: Login) {

    /** "This beacon is this person", so the scanners' sightings get a name. */
    fun register(beacon: String, person: String) =
        post("/v1/presence/register", JSONObject().put("beacon", beacon).put("person", person))

    /** Walking or still (null: can't tell), and metres climbed since the walk began. */
    fun motion(beacon: String, moving: Boolean?, climbM: Float?) {
        val body = JSONObject().put("beacon", beacon).put("moving", moving ?: JSONObject.NULL)
        if (climbM != null) body.put("climb_m", climbM.toDouble())
        post("/v1/presence/motion", body)
    }

    /** The phone left home Wi-Fi. */
    fun away(beacon: String) = post("/v1/presence/away", JSONObject().put("beacon", beacon))

    private fun post(path: String, body: JSONObject) {
        val conn = URI(login.url + path).toURL().openConnection() as HttpURLConnection
        try {
            conn.requestMethod = "POST"
            conn.connectTimeout = 5_000
            conn.readTimeout = 8_000
            conn.doOutput = true
            conn.setRequestProperty("Authorization", "Bearer ${login.token}")
            conn.setRequestProperty("Content-Type", "application/json")
            conn.outputStream.use { it.write(body.toString().toByteArray()) }
            val code = conn.responseCode
            runCatching {
                (if (code in 200..299) conn.inputStream else conn.errorStream)?.use { it.readBytes() }
            }
            if (code !in 200..299) error("HTTP $code from $path")
        } finally {
            conn.disconnect()
        }
    }

    companion object {
        /** null when the app has no saved login yet. */
        fun from(context: Context): PresenceApi? = Login.load(context)?.let { PresenceApi(it) }
    }
}
