package com.enoch.homevoice

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.provider.Settings
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive

/**
 * Map a room's Wi-Fi: Start, walk slowly around the room while the phone
 * scans, then Complete to save the readings as the room's map. Cancel throws
 * them away. Scanning only listens to the Wi-Fi radio; nothing is sent.
 */
@Composable
fun RoomMapDialog(vm: VoiceViewModel, room: Room, onDone: (String) -> Unit) {
    var running by remember { mutableStateOf(false) }
    val samples = remember { mutableStateListOf<Reading>() }
    var last by remember { mutableStateOf<Reading>(emptyMap()) }
    var throttled by remember { mutableIntStateOf(0) }
    var seconds by remember { mutableIntStateOf(0) }
    var add by remember { mutableStateOf(room.samples.isNotEmpty()) }
    var message by remember { mutableStateOf("") }
    var ssid by remember { mutableStateOf<String?>(null) }
    var ranging by remember { mutableStateOf<Set<String>?>(null) }
    // Re-read whenever the app comes back to the front, e.g. from Developer options.
    var throttling by remember { mutableStateOf(vm.locator.scanner.throttled()) }
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            throttling = vm.locator.scanner.throttled()
            if (throttling == false && message.startsWith("Turn off Wi-Fi scan throttling")) {
                message = "Scan throttling is off: readings will come every couple of seconds."
            }
        }
    }

    // Keep the screen on while walking around, or scanning stops with it.
    val view = LocalView.current
    DisposableEffect(running) {
        view.keepScreenOn = running
        onDispose { view.keepScreenOn = false }
    }
    LaunchedEffect(running) {
        if (!running) return@LaunchedEffect
        val started = System.currentTimeMillis()
        while (isActive) {
            val s = vm.locator.scanner.scan(ssid = ssid)
            if (s.reading.isNotEmpty()) ranging = (ranging ?: emptySet()) + s.ranging
            if (s.fresh && s.reading.isNotEmpty()) {
                samples.add(s.reading)
                last = s.reading
            } else if (!s.fresh) {
                throttled++
            }
            seconds = ((System.currentTimeMillis() - started) / 1000).toInt()
            // Android allows 4 scans per 2 minutes unless throttling is off:
            // when refused, wait before asking again.
            delay(if (s.fresh) 1_500 else 5_000)
            seconds = ((System.currentTimeMillis() - started) / 1000).toInt()
        }
    }

    AlertDialog(
        onDismissRequest = {},
        title = { Text("Map ${room.name}") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    "Tap Start, then walk slowly around ${room.name}: along the walls, into the corners, and where " +
                        "you usually sit or stand. Hold the phone the way you normally do. ${WifiMap.SUGGESTED_SAMPLES} or more " +
                        "readings covers the whole room best, then tap Complete.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                // null: Android 10 or older, which can't say, but may still throttle.
                if (throttling != false && !running && samples.isEmpty()) {
                    Text(
                        (if (throttling == true) "Android's Wi-Fi scan throttling is on" else "Android may be throttling Wi-Fi scans") +
                            ", so you'll get one reading about every 30 seconds and need several minutes. Turn off " +
                            "Developer options > Wi-Fi scan throttling first for one every couple of seconds.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                    OutlinedButton(onClick = { message = DeveloperSettings.openScanThrottling(context) }) {
                        Text("Open Developer options")
                    }
                }
                if (room.samples.isNotEmpty() && !running && samples.isEmpty()) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(add, { add = it })
                        Text(
                            "Keep existing ${room.samples.size} scan${if (room.samples.size == 1) "" else "s"} and add to them (uncheck to replace)",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                if (running || samples.isNotEmpty()) {
                    Text(
                        "${samples.size} reading${if (samples.size == 1) "" else "s"}" +
                            (if (samples.size < WifiMap.MIN_SAMPLES) " of ${WifiMap.MIN_SAMPLES} needed"
                            else if (samples.size < WifiMap.SUGGESTED_SAMPLES) " (${WifiMap.SUGGESTED_SAMPLES}+ covers the whole room best)" else "") +
                            " · ${seconds}s" +
                            if (running) " · scanning…" else " · paused",
                        fontWeight = FontWeight.SemiBold,
                    )
                }
                if (last.isNotEmpty()) {
                    Text("Last reading", style = MaterialTheme.typography.labelMedium)
                    last.entries.sortedByDescending { it.value }.take(8).forEach { (id, dbm) ->
                        Text(
                            "…${id.takeLast(8)}   $dbm dBm",
                            fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                ranging?.let { r ->
                    Text(
                        if (r.isEmpty()) "None of your access points offer Wi-Fi distance ranging (RTT), so rooms are " +
                            "told apart by signal strength. Floors still show clearly: each one between you and a node " +
                            "costs it 10 to 20 dB."
                        else "${r.size} of your access points offer Wi-Fi distance ranging (RTT), which can measure " +
                            "distance to about a meter. HomeVoice doesn't use it yet.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (throttled > 0 && throttling != false) {
                    Text(
                        "Android is limiting Wi-Fi scans to 4 every 2 minutes, so readings come slowly. Keep " +
                            "walking, or turn off Developer options > Wi-Fi scan throttling for one every couple " +
                            "of seconds.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                    OutlinedButton(onClick = { message = DeveloperSettings.openScanThrottling(context) }) {
                        Text("Open Developer options")
                    }
                }
                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.tertiary)
                }
            }
        },
        confirmButton = {
            when {
                running -> Button(
                    onClick = {
                        running = false
                        onDone(vm.saveMap(room.name, samples.toList(), add))
                    },
                    enabled = samples.size >= WifiMap.MIN_SAMPLES,
                ) { Text(if (samples.size >= WifiMap.MIN_SAMPLES) "Complete" else "Complete (${samples.size}/${WifiMap.MIN_SAMPLES})") }
                else -> Button(onClick = {
                    ssid = vm.locator.currentSsid()
                    if (ssid == null) {
                        message = "Connect to your home Wi-Fi first (and allow location), so the map only uses your own network."
                    } else {
                        message = ""
                        throttled = 0
                        running = true
                    }
                }) { Text("Start") }
            }
        },
        dismissButton = {
            TextButton(onClick = {
                running = false
                onDone("")
            }) { Text("Cancel") }
        },
    )
}

/**
 * Opens Developer options, asking Settings to highlight Wi-Fi scan throttling
 * (honored by stock Android and many phone makers' Settings; others just open
 * the page). If Developer options are off, opens About phone instead, where
 * tapping Build number 7 times turns them on. Returns what to tell the user.
 */
object DeveloperSettings {
    /** AOSP's key for the Wi-Fi scan throttling switch (WifiScanThrottlingPreferenceController). */
    private const val THROTTLING_KEY = "wifi_scan_throttling"

    fun enabled(context: Context): Boolean =
        Settings.Global.getInt(context.contentResolver, Settings.Global.DEVELOPMENT_SETTINGS_ENABLED, 0) != 0

    fun openScanThrottling(context: Context): String {
        if (!enabled(context)) {
            return if (start(context, Intent(Settings.ACTION_DEVICE_INFO_SETTINGS))) {
                "Developer options are off. On this page, tap Build number 7 times (on Samsung it's under " +
                    "Software information), then come back and tap the button again."
            } else {
                "Developer options are off. In Settings > About phone, tap Build number 7 times, then try again."
            }
        }
        val intent = Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)
            .putExtra(":settings:fragment_args_key", THROTTLING_KEY)
            .putExtra(":settings:show_fragment_args", Bundle().apply { putString(":settings:fragment_args_key", THROTTLING_KEY) })
        return if (start(context, intent)) {
            "Turn off Wi-Fi scan throttling (under Networking), then come back here."
        } else {
            "Couldn't open Developer options. Find it in Settings (often under System), then Wi-Fi scan throttling."
        }
    }

    private fun start(context: Context, intent: Intent): Boolean = try {
        context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        true
    } catch (_: ActivityNotFoundException) {
        false
    } catch (_: SecurityException) {
        false
    }
}
