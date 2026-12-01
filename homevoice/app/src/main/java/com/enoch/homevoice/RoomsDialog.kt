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
 * Set up rooms: map each one's Wi-Fi by walking around it, or save the Wi-Fi
 * node it connects to, or a GPS point. "Turn on the light" then means the
 * light in the room you're in.
 */
@Composable
fun RoomsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var message by remember { mutableStateOf("") }
    var newRoom by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var allowed by remember { mutableStateOf(vm.locator.hasPermission()) }
    var mapping by remember { mutableStateOf<Room?>(null) }
    var confirmClear by remember { mutableStateOf<String?>(null) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        allowed = result[Manifest.permission.ACCESS_FINE_LOCATION] == true
        if (allowed) vm.onLocationPermission() else message = "Without precise location Android hides the Wi-Fi node and GPS."
    }
    LaunchedEffect(Unit) { vm.checkRoom() }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Rooms") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    "Map each room's Wi-Fi by walking around it; that tells apart rooms that share a mesh node. " +
                        "A room's Wi-Fi node or a GPS point also work. Name rooms the way your devices are named " +
                        "(\"Office\", \"Kitchen\").",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (!allowed) {
                    Button(onClick = {
                        permission.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
                    }) { Text("Allow location") }
                }
                val g = vm.roomGuess
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        "Right now: " + (g?.room ?: "unknown") + (g?.let { " (${it.how})" } ?: ""),
                        Modifier.weight(1f),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    TextButton(onClick = { vm.checkRoom() }) { Text("Check") }
                }
                g?.detail?.takeIf { it.isNotEmpty() }?.let {
                    Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                vm.locator.currentNode()?.let {
                    Text("Wi-Fi node: $it", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (message.isNotEmpty()) Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)

                vm.rooms.forEach { room ->
                    OutlinedCard(Modifier.fillMaxWidth()) {
                        Column(Modifier.padding(12.dp)) {
                            Text(room.name, fontWeight = FontWeight.SemiBold)
                            Text(
                                (if (room.samples.isEmpty()) "No Wi-Fi map" else "Wi-Fi map: ${room.samples.size} readings") +
                                    " · ${room.nodes.size} Wi-Fi node${if (room.nodes.size == 1) "" else "s"} · " +
                                    if (room.lat != null) "GPS point set" else "no GPS point",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            // The signal range heard from each access point while mapping.
                            WifiMap.ranges(room.samples).take(6).forEach { (id, range) ->
                                Text(
                                    "…${id.takeLast(8)}   ${range.first} to ${range.last} dBm",
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            Row {
                                TextButton(onClick = { mapping = room }, enabled = allowed) {
                                    Text(if (room.samples.isEmpty()) "Map this room" else "Map again")
                                }
                                if (room.samples.isNotEmpty()) {
                                    if (confirmClear == room.name) {
                                        TextButton(onClick = {
                                            vm.clearMap(room.name)
                                            confirmClear = null
                                            message = "Cleared ${room.name}'s Wi-Fi map."
                                        }) { Text("Yes, clear it", color = MaterialTheme.colorScheme.error) }
                                    } else {
                                        TextButton(onClick = { confirmClear = room.name }) { Text("Clear map") }
                                    }
                                }
                            }
                            Row {
                                TextButton(onClick = { message = vm.addCurrentNode(room.name) }, enabled = allowed) { Text("Add this Wi-Fi node") }
                            }
                            Row {
                                TextButton(
                                    onClick = {
                                        busy = true
                                        message = "Getting a GPS fix…"
                                        scope.launch { message = vm.setLocationHere(room.name); busy = false }
                                    },
                                    enabled = allowed && !busy,
                                ) { Text("Set location here") }
                                TextButton(onClick = { vm.deleteRoom(room.name); message = "Removed ${room.name}." }) { Text("Delete") }
                            }
                        }
                    }
                }

                Row(verticalAlignment = Alignment.CenterVertically) {
                    OutlinedTextField(newRoom, { newRoom = it }, label = { Text("New room") }, singleLine = true, modifier = Modifier.weight(1f))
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
