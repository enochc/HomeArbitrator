package com.enoch.arbitrator

import android.content.Context
import org.json.JSONArray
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
    fun motion(beacon: String, moving: Boolean?, climbM: Float?, why: String, lagMs: Long, notes: ClimbNotes) {
        val body = JSONObject().put("beacon", beacon).put("moving", moving ?: JSONObject.NULL)
        if (climbM != null) body.put("climb_m", climbM.toDouble())
        body.put("why", why).put("lag_ms", lagMs)
        if (notes.noSteps) body.put("no_steps", true)
        if (notes.heightBack) body.put("height_back", true)
        if (notes.pressure.isNotEmpty()) {
            val readings = JSONArray()
            notes.pressure.forEach { (ago, hPa) -> readings.put(JSONArray().put(ago.toDouble()).put(hPa.toDouble())) }
            body.put("pressure", readings)
        }
        post("/v1/presence/motion", body)
    }

    /** The phone left home Wi-Fi. */
    fun away(beacon: String) = post("/v1/presence/away", JSONObject().put("beacon", beacon))

    /**
     * This phone will say when it leaves and comes home, or no longer. Turned
     * on, the server answers with the circle around home to watch.
     */
    fun homeWatch(beacon: String, on: Boolean): HomeCircle? {
        val text = send("PUT", "/v1/presence/home-watch", JSONObject().put("beacon", beacon).put("on", on))
        if (!on) return null
        val j = JSONObject(text)
        return HomeCircle(j.getDouble("lat"), j.getDouble("lon"), j.getDouble("radius_m"))
    }

    /** The phone left, or came home and how. Never where it is. */
    fun moved(beacon: String, home: Boolean, arrival: Arrival?) {
        val body = JSONObject().put("beacon", beacon).put("home", home)
        arrival?.by?.let { body.put("by", it) }
        arrival?.ownCar?.let { body.put("own_car", it) }
        send("POST", "/v1/presence/home", body)
    }

    /** The beacon or Bluetooth was turned off: nobody can tell where this phone is. */
    fun off(beacon: String) = post("/v1/presence/off", JSONObject().put("beacon", beacon))

    /**
     * The room the server has this phone in ("" for none). With [known] set
     * the server holds the request until the room is something else, for
     * [waitS] seconds at most.
     */
    fun watchRoom(beacon: String, known: String?, waitS: Int, onOpen: ((HttpURLConnection) -> Unit)? = null): String {
        val query = buildString {
            append("?beacon=").append(URLEncoder.encode(beacon, "UTF-8"))
            append("&wait_s=").append(waitS)
            if (known != null) append("&room=").append(URLEncoder.encode(known, "UTF-8"))
        }
        val conn = URI(login.url + "/v1/presence/watch" + query).toURL().openConnection() as HttpURLConnection
        onOpen?.invoke(conn)
        conn.connectTimeout = 5_000
        conn.readTimeout = (waitS + 10) * 1_000
        conn.setRequestProperty("Authorization", "Bearer ${login.token}")
        try {
            val code = conn.responseCode
            // Read to the end and not disconnected, so the next one reuses the connection.
            val text = (if (code in 200..299) conn.inputStream else conn.errorStream)?.use { it.readBytes().decodeToString() }.orEmpty()
            if (code !in 200..299) error("HTTP $code from /v1/presence/watch")
            val room = JSONObject(text)
            return if (room.isNull("room")) "" else room.getString("room")
        } catch (e: Throwable) {
            runCatching { conn.disconnect() }
            throw e
        }
    }

    private fun post(path: String, body: JSONObject) {
        send("POST", path, body)
    }

    private fun send(method: String, path: String, body: JSONObject): String {
        val conn = URI(login.url + path).toURL().openConnection() as HttpURLConnection
        try {
            conn.requestMethod = method
            conn.connectTimeout = 5_000
            conn.readTimeout = 8_000
            conn.doOutput = true
            conn.setRequestProperty("Authorization", "Bearer ${login.token}")
            conn.setRequestProperty("Content-Type", "application/json")
            conn.outputStream.use { it.write(body.toString().toByteArray()) }
            val code = conn.responseCode
            val text = runCatching {
                (if (code in 200..299) conn.inputStream else conn.errorStream)?.use { it.readBytes().decodeToString() }
            }.getOrNull().orEmpty()
            if (code !in 200..299) throw HttpError(code, path)
            return text
        } finally {
            conn.disconnect()
        }
    }

    class HttpError(val code: Int, path: String) : Exception("HTTP $code from $path")

    companion object {
        /** null when the app has no saved login yet. */
        fun from(context: Context): PresenceApi? = Login.load(context)?.let { PresenceApi(it) }
    }
}

/**
 * What a report says about a climb without steps: that this walk began with
 * one, that the phone is back at the height from before it, and the air
 * pressure of the minute before (seconds ago and hPa), for the log.
 */
class ClimbNotes(val noSteps: Boolean, val heightBack: Boolean, val pressure: List<Pair<Float, Float>>)
