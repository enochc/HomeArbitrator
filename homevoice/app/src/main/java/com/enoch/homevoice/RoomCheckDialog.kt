package com.enoch.homevoice

import android.Manifest
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.launch

/**
 * Opened when tapping Refresh (or the Room line) on the main screen: runs a
 * Wi-Fi scan, shows what room matched (and every mapped room's signal
 * distance), and lets you pick the room you're actually in — explaining why
 * the guess missed and saving the scan to the right room.
 */
@Composable
fun RoomCheckDialog(
    vm: VoiceViewModel,
    onManageRooms: () -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var allowed by remember { mutableStateOf(vm.locator.hasPermission()) }
    var throttling by remember { mutableStateOf(vm.locator.scanner.throttled()) }
    var selectedRoom by remember { mutableStateOf<String?>(null) }
    var correction by remember { mutableStateOf<WifiMap.Correction?>(null) }
    var note by remember { mutableStateOf("") }
    var newRoom by remember { mutableStateOf("") }
    var busySpot by remember { mutableStateOf(false) }

    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            allowed = vm.locator.hasPermission()
            throttling = vm.locator.scanner.throttled()
        }
    }

    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        allowed = result[Manifest.permission.ACCESS_FINE_LOCATION] == true
        if (allowed) vm.onLocationPermission() else note = "Precise location is needed for Android to share Wi-Fi scan results."
    }

    LaunchedEffect(Unit) {
        if (allowed) vm.checkRoom(fresh = true)
    }

    fun pickRoom(name: String, forceSave: Boolean = false) {
        selectedRoom = name
        note = ""
        correction = vm.selectRoomFromCheck(name, forceSave = forceSave)
    }

    val g = vm.roomGuess
    val unmapped = vm.rooms.filter { it.samples.isEmpty() }.map { it.name }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Current room") },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (!allowed) {
                    Text(
                        "Android hides Wi-Fi scan results without precise location permission.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Button(onClick = {
                        permission.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
                    }) { Text("Allow location") }
                } else {
                    OutlinedCard(Modifier.fillMaxWidth()) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            if (vm.checkingRoom || busySpot) {
                                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                                    Text("Scanning home Wi-Fi…", fontWeight = FontWeight.SemiBold)
                                }
                            } else {
                                Text(
                                    "Detected: " + (g?.room ?: "Unsure"),
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                val scanLine = when {
                                    g == null || g.reading.isEmpty() -> g?.how ?: "No Wi-Fi scan yet"
                                    g.fresh -> "Live Wi-Fi scan · ${g.reading.size} access point band${if (g.reading.size == 1) "" else "s"} (${g.how})"
                                    else -> "Cached scan from ${g.ageMs / 1000}s ago — Android throttled new scan (${g.how})"
                                }
                                Text(
                                    scanLine,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = if (g?.fresh == false && g.reading.isNotEmpty()) MaterialTheme.colorScheme.tertiary
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                if (g?.scores?.isNotEmpty() == true) {
                                    Text(
                                        "Distances: " + WifiMap.describe(g.scores),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                if (unmapped.isNotEmpty()) {
                                    Text(
                                        "No scans yet: " + unmapped.joinToString(", "),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                if (g?.fresh == false && g.reading.isNotEmpty() && throttling != false) {
                                    TextButton(
                                        onClick = { note = DeveloperSettings.openScanThrottling(context) },
                                        contentPadding = PaddingValues(0.dp),
                                    ) { Text("Turn off scan throttling in Developer options") }
                                }
                            }
                        }
                    }
                }

                correction?.let { c ->
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.secondaryContainer),
                    ) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                "Why: ${c.whyWrong}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            Text(
                                c.actionTaken,
                                style = MaterialTheme.typography.bodySmall,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                            val target = selectedRoom
                            if (!c.savedScan && target != null && g?.reading?.isNotEmpty() == true) {
                                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                    TextButton(
                                        enabled = !busySpot && !vm.checkingRoom,
                                        onClick = {
                                            busySpot = true
                                            scope.launch {
                                                note = vm.scanSpotForRoom(target)
                                                busySpot = false
                                            }
                                        },
                                        contentPadding = PaddingValues(0.dp),
                                    ) { Text("Scan live & save") }
                                    TextButton(
                                        onClick = { pickRoom(target, forceSave = true) },
                                        contentPadding = PaddingValues(0.dp),
                                    ) { Text("Save ${g.ageMs / 1000}s scan anyway") }
                                }
                            }
                        }
                    }
                }

                if (note.isNotEmpty()) {
                    Text(note, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }

                if (vm.rooms.isNotEmpty()) {
                    Text(
                        "Tap the room you're actually in to switch and update its Wi-Fi map:",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    vm.rooms.forEach { room ->
                        val isCurrent = g?.room == room.name
                        val dist = g?.scores?.firstOrNull { it.room == room.name }?.distance
                        OutlinedCard(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable(enabled = !vm.checkingRoom && !busySpot) { pickRoom(room.name) },
                            border = if (isCurrent) BorderStroke(2.dp, MaterialTheme.colorScheme.primary)
                            else CardDefaults.outlinedCardBorder(),
                        ) {
                            Row(
                                Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(Modifier.weight(1f)) {
                                    Text(room.name, fontWeight = if (isCurrent) FontWeight.Bold else FontWeight.Medium)
                                    val sub = buildString {
                                        if (room.samples.isEmpty()) append("No scans yet")
                                        else append("${room.samples.size} scan${if (room.samples.size == 1) "" else "s"}")
                                        if (dist != null) append(" · ${"%.1f".format(dist)} dB")
                                    }
                                    Text(sub, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                                if (isCurrent) {
                                    Icon(
                                        Icons.Filled.Check,
                                        contentDescription = "Selected",
                                        tint = MaterialTheme.colorScheme.primary,
                                        modifier = Modifier.size(20.dp),
                                    )
                                } else {
                                    Text(
                                        "Select",
                                        style = MaterialTheme.typography.labelMedium,
                                        color = MaterialTheme.colorScheme.primary,
                                    )
                                }
                            }
                        }
                    }
                    if (g?.room != null) {
                        TextButton(
                            onClick = {
                                selectedRoom = null
                                correction = null
                                vm.clearCurrentRoom()
                            },
                            contentPadding = PaddingValues(0.dp),
                        ) { Text("Not in any listed room") }
                    }
                }

                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = newRoom,
                        onValueChange = { newRoom = it },
                        label = { Text("Add room (e.g. Office)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(
                        enabled = newRoom.isNotBlank() && !vm.checkingRoom,
                        onClick = {
                            val trimmed = newRoom.trim()
                            vm.addRoom(trimmed)
                            newRoom = ""
                            pickRoom(trimmed)
                        },
                    ) { Text("Add") }
                }

                TextButton(
                    onClick = onManageRooms,
                    contentPadding = PaddingValues(0.dp),
                ) { Text("Room settings & Home Assistant sync…") }
            }
        },
        dismissButton = {
            TextButton(
                enabled = allowed && !vm.checkingRoom && !busySpot,
                onClick = {
                    correction = null
                    selectedRoom = null
                    note = ""
                    vm.checkRoom(fresh = true)
                },
            ) { Text("Scan again") }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Done") } },
    )
}
