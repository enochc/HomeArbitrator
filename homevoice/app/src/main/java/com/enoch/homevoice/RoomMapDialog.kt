package com.enoch.homevoice

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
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
    var add by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf("") }
    var ssid by remember { mutableStateOf<String?>(null) }
    var ranging by remember { mutableStateOf<Set<String>?>(null) }
    val throttledAtStart = remember { vm.locator.scanner.throttled() }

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
                        "you usually sit or stand. Hold the phone the way you normally do. Keep going until you have " +
                        "15 or more readings, then tap Complete. Map every room you want recognized: a room without " +
                        "a map can't compete with the ones that have one.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (throttledAtStart == true && !running && samples.isEmpty()) {
                    Text(
                        "Android's Wi-Fi scan throttling is on, so you'll get one reading about every 30 seconds and " +
                            "need several minutes. Turn it off first for one every couple of seconds: Settings > " +
                            "Developer options > Wi-Fi scan throttling.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                }
                if (room.samples.isNotEmpty() && !running && samples.isEmpty()) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(add, { add = it })
                        Text(
                            "Add to the ${room.samples.size} readings it has (otherwise they're replaced)",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                if (running || samples.isNotEmpty()) {
                    Text(
                        "${samples.size} reading${if (samples.size == 1) "" else "s"}" +
                            (if (samples.size < WifiMap.MIN_SAMPLES) " of ${WifiMap.MIN_SAMPLES} needed" else if (samples.size < 15) " (15+ is better)" else "") +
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
                if (throttled > 0) {
                    Text(
                        "Android is limiting Wi-Fi scans to 4 every 2 minutes, so readings come slowly. Keep " +
                            "walking, or turn off Developer options > Wi-Fi scan throttling for one every couple " +
                            "of seconds.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.tertiary,
                    )
                }
                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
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
