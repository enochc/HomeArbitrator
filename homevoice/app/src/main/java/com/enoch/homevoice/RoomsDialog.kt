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
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.launch

/**
 * Unified Rooms dialog used from both the main screen's room/refresh row and
 * Settings > Rooms: runs a read-only Wi-Fi scan, shows the matched or closest
 * room, lets you confirm or pick another room to save the scan into its rolling
 * signal stats (mean + spread), and manages Home Assistant room sync and walk
 * mapping in one place.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun RoomsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var allowed by remember { mutableStateOf(vm.locator.hasPermission()) }
    var throttling by remember { mutableStateOf(vm.locator.scanner.throttled()) }
    var correction by remember { mutableStateOf<WifiMap.Correction?>(null) }
    var message by remember { mutableStateOf("") }
    var newRoom by remember { mutableStateOf("") }
    var syncing by remember { mutableStateOf(false) }
    var mapping by remember { mutableStateOf<Room?>(null) }
    var expandedRooms by remember { mutableStateOf<Set<String>>(emptySet()) }
    var confirmClear by remember { mutableStateOf<String?>(null) }
    var confirmDelete by remember { mutableStateOf<String?>(null) }

    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            allowed = vm.locator.hasPermission()
            throttling = vm.locator.scanner.throttled()
        }
    }

    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        allowed = result[Manifest.permission.ACCESS_FINE_LOCATION] == true
        if (allowed) vm.onLocationPermission() else message = "Without precise location Android hides Wi-Fi scan results."
    }

    LaunchedEffect(Unit) {
        if (allowed || vm.token.isNotBlank()) vm.checkRoom(fresh = true)
    }
    // Current signal readings every 10 s only while this view is open.
    DisposableEffect(Unit) {
        vm.liveReadings = true
        onDispose { vm.liveReadings = false }
    }

    fun selectAndSave(name: String) {
        message = ""
        correction = vm.confirmOrSelectRoom(name)
    }

    val g = vm.roomGuess
    val unmapped = vm.rooms.filterNot { it.isMapped }.map { it.name }
    val candidate = g?.room ?: g?.closest?.room

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Rooms") },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (!allowed && g?.how?.startsWith("BLE") != true) {
                    Text(
                        "Android hides Wi-Fi scan results without precise location permission.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Button(onClick = {
                        permission.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
                    }) { Text("Allow location") }
                }
                if (allowed || vm.token.isNotBlank()) {
                    OutlinedCard(Modifier.fillMaxWidth()) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            if (vm.checkingRoom) {
                                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                                    Text("Scanning home Wi-Fi…", fontWeight = FontWeight.SemiBold)
                                }
                            } else {
                                val headline = when {
                                    g?.room != null -> "Matched: ${g.room}"
                                    g?.closest != null -> "Closest match: ${g.closest.room} (${"%.1f".format(g.closest.distance)} dB)"
                                    else -> "Room: unknown"
                                }
                                Text(headline, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)

                                val scanLine = when {
                                    g != null && g.how.startsWith("BLE") -> g.detail.ifEmpty { "Pi BLE scanner (${g.how})" }
                                    g == null || g.reading.isEmpty() -> g?.how ?: "No Wi-Fi scan yet"
                                    g.fresh -> "Live scan · ${g.reading.size} band${if (g.reading.size == 1) "" else "s"} (${g.how})"
                                    else -> "Cached scan from ${g.ageMs / 1000}s ago — throttled (${g.how})"
                                }
                                Text(
                                    scanLine,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = if (g?.fresh == false && g.reading.isNotEmpty()) MaterialTheme.colorScheme.tertiary
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
                                )

                                BleScannerList(vm.bleScanners, matched = g?.room)

                                if (vm.bleStatus.isNotEmpty() && g?.how?.startsWith("BLE") != true) {
                                    Text(
                                        "${vm.bleStatus} (Beacon: ${BleBeacon.statusText})",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.tertiary,
                                    )
                                }
                                if (g?.scores?.isNotEmpty() == true) {
                                    Text(
                                        "Distances: " + WifiMap.describe(g.scores),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                if (unmapped.isNotEmpty()) {
                                    Text(
                                        "No profile yet: " + unmapped.joinToString(", "),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }

                                if (candidate != null && g?.reading?.isNotEmpty() == true) {
                                    if (vm.scanSavedToRoom == candidate) {
                                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                            Icon(
                                                Icons.Filled.Check,
                                                contentDescription = null,
                                                tint = MaterialTheme.colorScheme.primary,
                                                modifier = Modifier.size(16.dp),
                                            )
                                            Text(
                                                "Scan saved to $candidate",
                                                style = MaterialTheme.typography.labelMedium,
                                                color = MaterialTheme.colorScheme.primary,
                                            )
                                        }
                                    } else {
                                        Button(
                                            onClick = { selectAndSave(candidate) },
                                            modifier = Modifier.fillMaxWidth(),
                                        ) { Text("Confirm $candidate & save scan") }
                                    }
                                }

                                if (g?.fresh == false && g.reading.isNotEmpty() && throttling != false) {
                                    TextButton(
                                        onClick = { message = DeveloperSettings.openScanThrottling(context) },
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
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            if (c.whyWrong.isNotEmpty()) {
                                Text(
                                    "Why: ${c.whyWrong}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                                )
                            }
                            Text(
                                c.actionTaken,
                                style = MaterialTheme.typography.bodySmall,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                            )
                        }
                    }
                }

                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }

                if (vm.rooms.isNotEmpty()) {
                    Text(
                        "Tap a room to select it and save this scan to its profile:",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    vm.rooms.forEach { room ->
                        val isCurrent = g?.room == room.name
                        val isClosestOnly = g?.room == null && g?.closest?.room == room.name
                        val isSavedHere = vm.scanSavedToRoom == room.name
                        val dist = g?.scores?.firstOrNull { it.room == room.name }?.distance
                        val expanded = room.name in expandedRooms
                        val bands = remember(room.bands) { WifiMap.bandsSorted(room) }

                        OutlinedCard(
                            modifier = Modifier.fillMaxWidth(),
                            border = when {
                                isCurrent -> BorderStroke(2.dp, MaterialTheme.colorScheme.primary)
                                isClosestOnly -> BorderStroke(1.5.dp, MaterialTheme.colorScheme.tertiary)
                                else -> CardDefaults.outlinedCardBorder()
                            },
                        ) {
                            Column {
                                Row(
                                    Modifier
                                        .fillMaxWidth()
                                        .clickable(enabled = allowed && !vm.checkingRoom) { selectAndSave(room.name) }
                                        .padding(start = 12.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Column(Modifier.weight(1f)) {
                                        val titleText = room.name + if (isClosestOnly) " (closest)" else ""
                                        Text(titleText, fontWeight = if (isCurrent || isClosestOnly) FontWeight.Bold else FontWeight.SemiBold)
                                        val sub = buildString {
                                            if (!room.isMapped) append("No Wi-Fi profile yet")
                                            else append("${room.scans} scan${if (room.scans == 1) "" else "s"} · ${room.bands.size} band${if (room.bands.size == 1) "" else "s"}")
                                            if (dist != null) append(" · ${"%.1f".format(dist)} dB")
                                        }
                                        Text(sub, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                    if (isSavedHere || isCurrent) {
                                        Icon(
                                            Icons.Filled.Check,
                                            contentDescription = "Selected",
                                            tint = MaterialTheme.colorScheme.primary,
                                            modifier = Modifier.size(18.dp),
                                        )
                                        Spacer(Modifier.width(4.dp))
                                    }
                                    TextButton(
                                        onClick = {
                                            confirmClear = null
                                            confirmDelete = null
                                            expandedRooms = if (expanded) expandedRooms - room.name else expandedRooms + room.name
                                        },
                                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                                    ) { Text(if (expanded) "Hide" else "Manage") }
                                }

                                if (expanded) {
                                    HorizontalDivider(Modifier.padding(horizontal = 12.dp))
                                    Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                        if (bands.isNotEmpty()) {
                                            Text("Signal profile (mean ± spread)", style = MaterialTheme.typography.labelSmall)
                                            bands.take(8).forEach { (id, b) ->
                                                Text(
                                                    "…${id.takeLast(8)}   ${WifiMap.formatBand(b)}",
                                                    fontFamily = FontFamily.Monospace,
                                                    style = MaterialTheme.typography.labelSmall,
                                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                )
                                            }
                                        }
                                        FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                            TextButton(
                                                onClick = {
                                                    confirmClear = null
                                                    confirmDelete = null
                                                    mapping = room
                                                },
                                                enabled = allowed,
                                            ) { Text("Walk map…") }

                                            if (room.isMapped) {
                                                if (confirmClear == room.name) {
                                                    TextButton(onClick = {
                                                        vm.clearMap(room.name)
                                                        confirmClear = null
                                                        correction = null
                                                        message = "Cleared ${room.name}'s Wi-Fi profile."
                                                    }) { Text("Confirm clear", color = MaterialTheme.colorScheme.error) }
                                                } else {
                                                    TextButton(onClick = {
                                                        confirmDelete = null
                                                        confirmClear = room.name
                                                    }) { Text("Clear profile") }
                                                }
                                            }

                                            if (confirmDelete == room.name) {
                                                TextButton(onClick = {
                                                    vm.deleteRoom(room.name)
                                                    confirmDelete = null
                                                    correction = null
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
                        }
                    }

                    if (g?.room != null || vm.scanSavedToRoom != null) {
                        TextButton(
                            onClick = {
                                correction = null
                                vm.clearCurrentRoom()
                            },
                            contentPadding = PaddingValues(0.dp),
                        ) { Text("Not in any listed room") }
                    }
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

                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = newRoom,
                        onValueChange = { newRoom = it },
                        label = { Text("Add room (e.g. Office)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(
                        enabled = newRoom.isNotBlank(),
                        onClick = {
                            val trimmed = newRoom.trim()
                            val res = vm.addRoom(trimmed)
                            if (res.startsWith("Added")) {
                                newRoom = ""
                                if (allowed && g?.reading?.isNotEmpty() == true && !vm.checkingRoom) {
                                    selectAndSave(trimmed)
                                } else {
                                    message = res
                                }
                            } else {
                                message = res
                            }
                        },
                    ) { Text("Add") }
                }
            }
        },
        dismissButton = {
            TextButton(
                enabled = (allowed || vm.token.isNotBlank()) && !vm.checkingRoom,
                onClick = {
                    correction = null
                    message = ""
                    vm.checkRoom(fresh = true)
                },
            ) { Text("Refresh scan") }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Done") } },
    )

    mapping?.let { room ->
        RoomMapDialog(vm, room) { result ->
            mapping = null
            if (result.isNotEmpty()) {
                correction = null
                message = result
            }
        }
    }
}

/**
 * Each Pi's latest reading of this phone, strongest first, so rooms can be
 * compared while walking around. Readings older than 30 s are not used to
 * pick the room and are shown dimmed.
 */
@Composable
private fun BleScannerList(scanners: List<BleScannerState>, matched: String?) {
    if (scanners.isEmpty()) return
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(
            "Bluetooth scanners",
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
        )
        scanners.forEach { s ->
            val dim = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f)
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    s.room,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall,
                    fontWeight = if (s.room == matched) FontWeight.SemiBold else FontWeight.Normal,
                    color = if (s.fresh) MaterialTheme.colorScheme.onSurface else dim,
                )
                Text(
                    "${s.rssi.toInt()} dBm",
                    style = MaterialTheme.typography.bodySmall,
                    fontWeight = if (s.room == matched) FontWeight.SemiBold else FontWeight.Normal,
                    color = if (s.fresh) MaterialTheme.colorScheme.onSurface else dim,
                )
                Text(
                    if (s.fresh) "  ${s.ageSec}s ago" else "  not heard for ${s.ageSec}s",
                    style = MaterialTheme.typography.labelSmall,
                    color = dim,
                )
            }
        }
        if (scanners.size == 1) {
            Text(
                "Only ${scanners[0].room} has heard this phone since MeatHandler started.",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
