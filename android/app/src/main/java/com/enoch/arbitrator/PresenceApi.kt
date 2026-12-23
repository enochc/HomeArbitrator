package com.enoch.arbitrator

import android.content.Context
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder

/**
 * The phone's presence reports to Arbitrator, which passes them on to the
 * room presence service. Uses the app's one Arbitrator token. Blocking: call
 * from a background thread.
 */
class PresenceApi(private val login: Login) {

    /** "This beacon is this person", so the scanners' sightings get a name. */
    fun register(beacon: String, person: String) =
        post("/v1/presence/register", JSONObject().put("beacon", beacon).put("person", person))

    /**
     * Walking or still (null: can't tell), and metres climbed since the walk
     * began. [why] and [lagMs] (how old the sensor reading was) are for the log.
     */
    fun motion(beacon: String, moving: Boolean?, climbM: Float?, why: String, lagMs: Long) {
        val body = JSONObject().put("beacon", beacon).put("moving", moving ?: JSONObject.NULL)
        if (climbM != null) body.put("climb_m", climbM.toDouble())
        body.put("why", why).put("lag_ms", lagMs)
        post("/v1/presence/motion", body)
    }

    /** The phone left home Wi-Fi. */
    fun away(beacon: String) = post("/v1/presence/away", JSONObject().put("beacon", beacon))

    /** The beacon or Bluetooth was turned off: nobody can tell where this phone is. */
    fun off(beacon: String) = post("/v1/presence/off", JSONObject().put("beacon", beacon))

    /**
     * The room the server has this phone in ("" for none). With [known] set
     * the server holds the request until the room is something else, for
     * [waitS] seconds at most.
     */
    fun watchRoom(beacon: String, known: String?, waitS: Int): String {
        val query = buildString {
            append("?beacon=").append(URLEncoder.encode(beacon, "UTF-8"))
            append("&wait_s=").append(waitS)
            if (known != null) append("&room=").append(URLEncoder.encode(known, "UTF-8"))
        }
        val conn = URI(login.url + "/v1/presence/watch" + query).toURL().openConnection() as HttpURLConnection
        conn.connectTimeout = 5_000
        conn.readTimeout = (waitS + 10) * 1_000
        conn.setRequestProperty("Authorization", "Bearer ${login.token}")
        val code = conn.responseCode
        // Read to the end and not disconnected, so the next one reuses the connection.
        val text = (if (code in 200..299) conn.inputStream else conn.errorStream)?.use { it.readBytes().decodeToString() }.orEmpty()
        if (code !in 200..299) error("HTTP $code from /v1/presence/watch")
        val room = JSONObject(text)
        return if (room.isNull("room")) "" else room.getString("room")
    }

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
