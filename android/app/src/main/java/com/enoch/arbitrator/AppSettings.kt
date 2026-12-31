package com.enoch.arbitrator

import android.content.Context
import org.json.JSONObject
import java.io.File

/**
 * What the background services need from the app's settings. The Rust side
 * owns `settings.json` (src/prefs.rs) and the login (SecretStore); this only
 * reads them, fresh each time, so a change in the app takes effect at once.
 */
data class AppSettings(
    val personName: String,
    val bleBeacon: Boolean,
    val bleFast: Boolean,
    /** Notify when this phone's room changes. */
    val roomAlerts: Boolean,
    /** Tell the server when this phone leaves home and comes back. */
    val homeWatch: Boolean,
    /** Comma-separated home Wi-Fi names; empty means any Wi-Fi. */
    val homeSsid: String,
) {
    val homeSsids: List<String>
        get() = homeSsid.split(",").map { it.trim() }.filter { it.isNotEmpty() }

    companion object {
        fun load(context: Context): AppSettings {
            val j = runCatching { JSONObject(File(context.filesDir, "settings.json").readText()) }.getOrNull() ?: JSONObject()
            return AppSettings(
                personName = j.optString("person_name", "").trim(),
                bleBeacon = j.optBoolean("ble_beacon", true),
                bleFast = j.optBoolean("ble_fast", false),
                roomAlerts = j.optBoolean("room_alerts", false),
                homeWatch = j.optBoolean("home_watch", false),
                homeSsid = j.optString("home_ssid", ""),
            )
        }
    }
}

/** The server URL and token the app saved (src/secrets.rs writes "v1\nurl\ntoken"). */
data class Login(val url: String, val token: String) {
    companion object {
        fun load(context: Context): Login? {
            val parts = SecretStore(context).load()?.split('\n', limit = 3) ?: return null
            if (parts.size != 3 || parts[0] != "v1" || parts[2].isBlank()) return null
            return Login(parts[1].trimEnd('/'), parts[2])
        }
    }
}
