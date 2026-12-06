package com.enoch.homevoice

import android.Manifest
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

/**
 * Manage rooms linked to Home Assistant: sync room names from Home Assistant,
 * add a quick Wi-Fi spot scan where you're standing, or walk around a room for
 * full Wi-Fi coverage. "Turn on the light" then targets the room you're in.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun RoomsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var message by remember { mutableStateOf("") }
    var newRoom by remember { mutableStateOf("") }
    var busyRoom by remember { mutableStateOf<String?>(null) }
    var syncing by remember { mutableStateOf(false) }
    var allowed by remember { mutableStateOf(vm.locator.hasPermission()) }
    var mapping by remember { mutableStateOf<Room?>(null) }
    var showCheck by remember { mutableStateOf(false) }
    var confirmClear by remember { mutableStateOf<String?>(null) }
    var confirmDelete by remember { mutableStateOf<String?>(null) }
    var expandedSignals by remember { mutableStateOf<Set<String>>(emptySet()) }

    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        allowed = result[Manifest.permission.ACCESS_FINE_LOCATION] == true
        if (allowed) vm.onLocationPermission() else message = "Without precise location Android hides Wi-Fi scan results."
    }
    LaunchedEffect(Unit) { if (allowed) vm.checkRoom() }

    if (showCheck) {
        RoomCheckDialog(
            vm = vm,
            onManageRooms = { showCheck = false },
            onDismiss = { showCheck = false },
        )
        return
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Rooms") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    "Rooms match your Home Assistant areas and device names (\"Office\", \"Family Room\"). " +
                        "Stand in a room and tap Scan here for a quick reading, or Walk map while moving around it.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (!allowed) {
                    Button(onClick = {
                        permission.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
                    }) { Text("Allow location") }
                }

                if (vm.token.isNotBlank()) {
                    OutlinedButton(
                        enabled = !syncing,
                        onClick = {
                            syncing = true
                            message = "Checking Home Assistant…"
                            scope.launch {
                                message = try {
                                    vm.syncRoomsFromHa()
                                } catch (e: Exception) {
                                    e.message ?: "Couldn't load rooms from Home Assistant."
                                }
                                syncing = false
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) { Text(if (syncing) "Syncing…" else "Sync rooms from Home Assistant") }
                }

                val g = vm.roomGuess
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        "Right now: " + (g?.room ?: "unknown") + (g?.let { " (${it.how})" } ?: ""),
                        Modifier.weight(1f),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    TextButton(onClick = { showCheck = true }, enabled = allowed) { Text("Check…") }
                }
                g?.detail?.takeIf { it.isNotEmpty() }?.let {
                    Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }

                vm.rooms.forEach { room ->
                    val ranges = remember(room.samples) { WifiMap.ranges(room.samples) }
                    val showSignals = room.name in expandedSignals
                    OutlinedCard(Modifier.fillMaxWidth()) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Column(Modifier.weight(1f)) {
                                    Text(room.name, fontWeight = FontWeight.SemiBold)
                                    val status = when {
                                        room.samples.isEmpty() -> "No Wi-Fi scans yet"
                                        room.samples.size < 8 -> "${room.samples.size} Wi-Fi scan${if (room.samples.size == 1) "" else "s"} · ${ranges.size} band${if (ranges.size == 1) "" else "s"}"
                                        else -> "${room.samples.size} Wi-Fi scans · ${ranges.size} band${if (ranges.size == 1) "" else "s"}"
                                    }
                                    Text(
                                        status,
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                if (ranges.isNotEmpty()) {
                                    TextButton(onClick = {
                                        expandedSignals = if (showSignals) expandedSignals - room.name else expandedSignals + room.name
                                    }) { Text(if (showSignals) "Hide signals" else "Signals") }
                                }
                            }

                            if (showSignals) {
                                ranges.take(8).forEach { (id, range) ->
                                    Text(
                                        "…${id.takeLast(8)}   ${range.first} to ${range.last} dBm",
                                        fontFamily = FontFamily.Monospace,
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }

                            FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                TextButton(
                                    enabled = allowed && busyRoom == null,
                                    onClick = {
                                        confirmClear = null
                                        confirmDelete = null
                                        busyRoom = room.name
                                        message = "Scanning Wi-Fi for ${room.name}…"
                                        scope.launch {
                                            message = vm.scanSpotForRoom(room.name)
                                            busyRoom = null
                                        }
                                    },
                                ) { Text(if (busyRoom == room.name) "Scanning…" else "Scan here") }

                                TextButton(
                                    onClick = {
                                        confirmClear = null
                                        confirmDelete = null
                                        mapping = room
                                    },
                                    enabled = allowed && busyRoom == null,
                                ) { Text(if (room.samples.isEmpty()) "Walk map" else "Walk map…") }

                                if (room.samples.isNotEmpty()) {
                                    if (confirmClear == room.name) {
                                        TextButton(onClick = {
                                            vm.clearMap(room.name)
                                            confirmClear = null
                                            message = "Cleared ${room.name}'s Wi-Fi scans."
                                        }) { Text("Confirm clear", color = MaterialTheme.colorScheme.error) }
                                    } else {
                                        TextButton(onClick = {
                                            confirmDelete = null
                                            confirmClear = room.name
                                        }) { Text("Clear scans") }
                                    }
                                }

                                if (confirmDelete == room.name) {
                                    TextButton(onClick = {
                                        vm.deleteRoom(room.name)
                                        confirmDelete = null
                                        message = "Removed ${room.name}."
                                    }) { Text("Confirm delete", color = MaterialTheme.colorScheme.error) }
                                } else {
                                    TextButton(onClick = {
                                        confirmClear = null
                                        confirmDelete = room.name
                                    }) { Text("Delete") }
                                }
                            }
                        }
                    }
                }

                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        newRoom,
                        { newRoom = it },
                        label = { Text("New room") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(onClick = {
                        message = vm.addRoom(newRoom)
                        if (message.startsWith("Added")) newRoom = ""
                    }) { Text("Add") }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Done") } },
    )
    mapping?.let { room ->
        RoomMapDialog(vm, room) { result ->
            mapping = null
            if (result.isNotEmpty()) message = result
        }
    }
}
