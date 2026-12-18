package com.enoch.homevoice

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.text.format.DateFormat
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import java.util.Date
import kotlin.math.roundToInt

class MainActivity : ComponentActivity() {
    private val vm: VoiceViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val autoListen = savedInstanceState == null
        setContent {
            val scheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()
            MaterialTheme(colorScheme = scheme) {
                Surface(Modifier.fillMaxSize()) { VoiceScreen(vm, autoListen) }
            }
        }
    }

    override fun onStop() {
        super.onStop()
        vm.cancelListening()
    }
}

@Composable
private fun VoiceScreen(vm: VoiceViewModel, autoListen: Boolean) {
    val context = LocalContext.current
    var showSettings by remember { mutableStateOf(vm.token.isBlank()) }
    var showRooms by remember { mutableStateOf(false) }

    val micPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) vm.startListening(context)
    }
    val blePermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) vm.onBlePermission()
    }
    fun listen() {
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            vm.startListening(context)
        } else {
            micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    // Opening the app is the "wake word" for now: start listening right away.
    LaunchedEffect(Unit) {
        if (vm.bleBeaconEnabled && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !BleBeacon.hasPermission(context)) {
            blePermission.launch(Manifest.permission.BLUETOOTH_ADVERTISE)
        } else {
            BleBeacon.sync(context)
        }
        if (autoListen && vm.listenOnOpen && vm.token.isNotBlank()) listen()
    }
    // Every time the app opens or comes back to the screen: a fresh room pull,
    // then live updates from MeatHandler until it leaves the screen. Nothing
    // runs while the app is closed or in the background.
    val screenLifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(screenLifecycle, vm.token) {
        if (vm.token.isBlank()) return@LaunchedEffect
        screenLifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            vm.checkRoom()
            vm.watchPresence()
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .systemBarsPadding()
            .padding(16.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Home Voice", style = MaterialTheme.typography.headlineSmall)
                if (vm.rooms.isNotEmpty() || vm.roomGuess != null || vm.token.isNotBlank()) {
                    val g = vm.roomGuess
                    // Tapping the room line or its refresh button opens the unified Rooms dialog
                    // to run a read-only Wi-Fi scan and confirm or pick the room you're in.
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.clickable { showRooms = true },
                    ) {
                        val roomLabel = when {
                            vm.checkingRoom -> "Room: checking…"
                            g?.room != null -> "Room: ${g.room} (${g.how})"
                            g?.closest != null -> "Room: closest is ${g.closest.room} (${"%.1f".format(g.closest.distance)} dB — tap to confirm)"
                            else -> "Room: unknown" + (g?.let { " (${it.how})" } ?: "")
                        }
                        // weight(fill = false) keeps a long line from pushing the button off screen.
                        Text(
                            roomLabel + (if (!vm.checkingRoom) vm.roomCheckedAt?.let { " · " + DateFormat.getTimeFormat(context).format(Date(it)) }.orEmpty() else ""),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        // Spinner while checking, a check mark when done, then the refresh button again.
                        Box(Modifier.size(32.dp), contentAlignment = Alignment.Center) {
                            when {
                                vm.checkingRoom -> CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                                vm.roomJustChecked -> Icon(
                                    Icons.Filled.Check, "Room checked", Modifier.size(18.dp),
                                    tint = MaterialTheme.colorScheme.primary,
                                )
                                else -> IconButton(onClick = { showRooms = true }, modifier = Modifier.size(32.dp)) {
                                    Icon(Icons.Filled.Refresh, "Check or change room", Modifier.size(18.dp))
                                }
                            }
                        }
                    }
                }
            }
            IconButton(onClick = { showSettings = true }) { Icon(Icons.Filled.Settings, "Settings") }
        }

        Spacer(Modifier.weight(1f))

        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            MicButton(vm.phase, vm.level) {
                when (vm.phase) {
                    Phase.Idle -> listen()
                    Phase.Listening -> vm.stopListening()
                    Phase.Thinking -> {}
                }
            }
        }

        Column(
            Modifier
                .weight(1f)
                .fillMaxWidth()
                .padding(top = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            val activeStatus = when (vm.phase) {
                Phase.Listening -> vm.partial.ifEmpty { "Listening…" }
                Phase.Thinking -> if (vm.partial.isNotEmpty()) "“${vm.partial}” · ${vm.busyLabel.lowercase()}" else vm.busyLabel
                Phase.Idle -> null
            }
            if (activeStatus != null) {
                Text(
                    activeStatus,
                    style = MaterialTheme.typography.bodyLarge,
                    textAlign = TextAlign.Center,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 12.dp),
                )
            }

            if (vm.history.isNotEmpty()) {
                LazyColumn(
                    Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(vm.history) { e ->
                        ExchangeCard(e, onRefresh = { vm.refreshAndRetry(e.you) }.takeIf { vm.phase == Phase.Idle })
                    }
                }
            }
        }
    }

    if (showRooms) RoomsDialog(vm) { showRooms = false }
    if (showSettings) SettingsDialog(vm) { showSettings = false }
}

/**
 * Push-to-talk button styled after the HomeVoice launcher icon: deep violet →
 * indigo → cyan-teal gradient, soft concentric halo rings, cyan sound-wave
 * arcs, and golden sparkle accent.
 */
@Composable
private fun MicButton(phase: Phase, level: Float, onClick: () -> Unit) {
    val pulse by animateFloatAsState(
        targetValue = if (phase == Phase.Listening) 1f + level * 0.22f else 1f,
        label = "pulse",
    )
    val accent = when (phase) {
        Phase.Listening -> Color(0xFFF87171)
        Phase.Thinking -> Color(0xFFFCD34D)
        Phase.Idle -> Color(0xFF67E8F9)
    }
    val iconGradient = remember {
        Brush.linearGradient(
            colors = listOf(Color(0xFF2E1065), Color(0xFF3730A3), Color(0xFF0E7490)),
            start = Offset.Zero,
            end = Offset(400f, 400f),
        )
    }

    Box(
        modifier = Modifier.size(168.dp),
        contentAlignment = Alignment.Center,
    ) {
        // Outer animated halo ring
        Box(
            Modifier
                .size(160.dp)
                .scale(pulse)
                .clip(CircleShape)
                .background(accent.copy(alpha = if (phase == Phase.Listening) 0.24f else 0.12f))
                .border(1.5.dp, accent.copy(alpha = if (phase == Phase.Listening) 0.7f else 0.35f), CircleShape),
        )

        // Main circular button matching ic_launcher_background + ic_launcher_foreground
        Box(
            Modifier
                .size(136.dp)
                .shadow(elevation = 10.dp, shape = CircleShape)
                .clip(CircleShape)
                .background(iconGradient)
                .border(1.5.dp, Color(0xFF67E8F9).copy(alpha = 0.55f), CircleShape)
                .clickable(enabled = phase != Phase.Thinking, onClick = onClick),
            contentAlignment = Alignment.Center,
        ) {
            Canvas(Modifier.fillMaxSize()) {
                val c = Offset(size.width / 2f, size.height / 2f)
                // Concentric translucent white circles from ic_launcher_background
                drawCircle(Color.White.copy(alpha = 0.07f), radius = size.minDimension * 0.39f, center = c)
                drawCircle(Color.White.copy(alpha = 0.06f), radius = size.minDimension * 0.26f, center = c)

                if (phase != Phase.Thinking) {
                    val s = size.minDimension / 108f
                    val waveColor = if (phase == Phase.Listening) Color(0xFFFCA5A5) else Color(0xFF67E8F9)
                    val innerAlpha = if (phase == Phase.Listening) 1f else 0.9f
                    val outerAlpha = if (phase == Phase.Listening) (0.55f + 0.45f * level).coerceAtMost(1f) else 0.48f
                    val waveStroke = Stroke(width = 3.2f * s, cap = StrokeCap.Round)

                    // Right inner & outer sound-wave arcs
                    drawPath(
                        Path().apply {
                            moveTo(72f * s, 43f * s)
                            quadraticTo(77.5f * s, 52f * s, 72f * s, 61f * s)
                        },
                        color = waveColor.copy(alpha = innerAlpha),
                        style = waveStroke,
                    )
                    drawPath(
                        Path().apply {
                            moveTo(78f * s, 37.5f * s)
                            quadraticTo(87f * s, 52f * s, 78f * s, 66.5f * s)
                        },
                        color = waveColor.copy(alpha = outerAlpha),
                        style = waveStroke,
                    )

                    // Left inner & outer sound-wave arcs
                    drawPath(
                        Path().apply {
                            moveTo(36f * s, 43f * s)
                            quadraticTo(30.5f * s, 52f * s, 36f * s, 61f * s)
                        },
                        color = waveColor.copy(alpha = innerAlpha),
                        style = waveStroke,
                    )
                    drawPath(
                        Path().apply {
                            moveTo(30f * s, 37.5f * s)
                            quadraticTo(21f * s, 52f * s, 30f * s, 66.5f * s)
                        },
                        color = waveColor.copy(alpha = outerAlpha),
                        style = waveStroke,
                    )

                    // Golden 4-point sparkle from ic_launcher_foreground
                    drawPath(
                        Path().apply {
                            val cx = 69.5f * s
                            val cy = 30.5f * s
                            val arm = 5.8f * s
                            val waist = 1.6f * s
                            moveTo(cx, cy - arm)
                            lineTo(cx + waist, cy - waist)
                            lineTo(cx + arm, cy)
                            lineTo(cx + waist, cy + waist)
                            lineTo(cx, cy + arm)
                            lineTo(cx - waist, cy + waist)
                            lineTo(cx - arm, cy)
                            lineTo(cx - waist, cy - waist)
                            close()
                        },
                        color = Color(0xFFFCD34D),
                    )
                }
            }

            if (phase == Phase.Thinking) {
                CircularProgressIndicator(
                    color = Color(0xFFFCD34D),
                    strokeWidth = 3.5.dp,
                    modifier = Modifier.size(64.dp),
                )
            } else {
                Icon(
                    painter = painterResource(R.drawable.ic_mic),
                    contentDescription = if (phase == Phase.Listening) "Stop listening" else "Talk",
                    tint = Color.White,
                    modifier = Modifier.size(56.dp),
                )
            }
        }
    }
}

@Composable
private fun ExchangeCard(e: Exchange, onRefresh: (() -> Unit)?) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp)) {
            if (e.you.isNotEmpty()) {
                Text("You: ${e.you}", style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
                Spacer(Modifier.height(4.dp))
            }
            Text(
                e.reply,
                style = MaterialTheme.typography.bodyLarge,
                color = if (e.ok) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.error,
            )
            Text(e.detail, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (e.canRefresh && e.you.isNotEmpty() && onRefresh != null) {
                TextButton(onClick = onRefresh, contentPadding = PaddingValues(0.dp)) {
                    Text(stringResource(R.string.refresh_and_retry))
                }
            }
        }
    }
}

@Composable
private fun SettingsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val context = LocalContext.current
    var url by remember { mutableStateOf(vm.serverUrl) }
    var token by remember { mutableStateOf(vm.token) }
    var person by remember { mutableStateOf(vm.personName) }
    var bleBeacon by remember { mutableStateOf(vm.bleBeaconEnabled) }
    var homeSsid by remember { mutableStateOf(vm.homeSsid) }
    var bleFast by remember { mutableStateOf(vm.bleFastEnabled) }
    var hasBgLoc by remember { mutableStateOf(BleBeacon.hasBackgroundLocation(context)) }
    var speak by remember { mutableStateOf(vm.speakReplies) }
    var listenOnOpen by remember { mutableStateOf(vm.listenOnOpen) }
    var volume by remember { mutableFloatStateOf(vm.replyVolume.toFloat()) }
    var voice by remember { mutableStateOf(vm.voiceName) }
    var voiceMenu by remember { mutableStateOf(false) }
    var showRooms by remember { mutableStateOf(false) }
    var showFacts by remember { mutableStateOf(false) }
    var showHomeAway by remember { mutableStateOf(false) }
    val blePermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) vm.onBlePermission()
    }
    var hasMotion by remember { mutableStateOf(MotionWatcher.hasPermission(context)) }
    val motionLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        hasMotion = MotionWatcher.hasPermission(context)
        vm.onBlePermission()
    }
    val bgLocLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        hasBgLoc = BleBeacon.hasBackgroundLocation(context)
        vm.onBlePermission()
    }
    val fineLocLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        val fine = result[Manifest.permission.ACCESS_FINE_LOCATION] == true
        if (fine) {
            vm.onLocationPermission()
            if (homeSsid.isBlank()) vm.locator.currentSsid()?.let { homeSsid = it }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && !BleBeacon.hasBackgroundLocation(context)) {
                bgLocLauncher.launch(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
            }
        }
        hasBgLoc = BleBeacon.hasBackgroundLocation(context)
        vm.onBlePermission()
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            val nowBg = BleBeacon.hasBackgroundLocation(context)
            if (nowBg != hasBgLoc) {
                hasBgLoc = nowBg
                vm.onBlePermission()
            }
            val nowMotion = MotionWatcher.hasPermission(context)
            if (nowMotion != hasMotion) {
                hasMotion = nowMotion
                vm.onBlePermission()
            }
        }
    }
    // Every change is saved as it's made, so there's nothing to confirm or
    // cancel: Close (or back, or tapping outside) just closes.
    LaunchedEffect(url, token, speak, listenOnOpen, volume, voice, person, bleBeacon, homeSsid, bleFast) {
        vm.saveSettings(url, token, speak, listenOnOpen, volume.roundToInt(), voice, person, bleBeacon, homeSsid, bleFast)
    }
    if (showHomeAway) {
        HomeAwayDialog(vm) { showHomeAway = false }
        return
    }
    if (showRooms) {
        RoomsDialog(vm) { showRooms = false }
        return
    }
    if (showFacts) {
        FactsDialog(vm) { showFacts = false }
        return
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Settings") },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedTextField(url, { url = it }, label = { Text("Server") }, singleLine = true)
                OutlinedTextField(
                    token, { token = it },
                    label = { Text("Voice token (MH_VOICE_TOKEN)") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                )
                OutlinedTextField(
                    person, { person = it },
                    label = { Text("Your name (e.g. Enoch)") },
                    singleLine = true,
                )
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text("Room presence beacon")
                            Text(
                                BleBeacon.statusText,
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Switch(bleBeacon, { on ->
                            bleBeacon = on
                            if (on && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !BleBeacon.hasPermission(context)) {
                                blePermLauncher.launch(Manifest.permission.BLUETOOTH_ADVERTISE)
                            }
                        })
                    }
                    if (bleBeacon) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) {
                                Text("Faster room changes")
                                Text(
                                    if (bleFast) "Medium power: 4 beacons a second" else "Low power: 1 beacon a second",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            Switch(bleFast, { bleFast = it })
                        }
                        Column {
                            Text("Room changes only while walking")
                            Text(
                                "Motion: ${MotionWatcher.statusText}",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            if (!hasMotion && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                TextButton(
                                    onClick = { motionLauncher.launch(Manifest.permission.ACTIVITY_RECOGNITION) },
                                    contentPadding = PaddingValues(0.dp),
                                ) { Text("Allow Physical activity (keeps your room steady while you sit)") }
                            }
                        }
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            OutlinedTextField(
                                value = homeSsid,
                                onValueChange = { homeSsid = it },
                                label = { Text("Home Wi-Fi SSID") },
                                placeholder = { Text("Any Wi-Fi") },
                                singleLine = true,
                                modifier = Modifier.weight(1f),
                            )
                            TextButton(onClick = {
                                if (!BleBeacon.hasFineLocation(context)) {
                                    fineLocLauncher.launch(
                                        arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION)
                                    )
                                } else {
                                    vm.locator.currentSsid()?.let { homeSsid = it }
                                }
                            }) { Text("Use current") }
                        }
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !BleBeacon.hasPermission(context)) {
                            TextButton(
                                onClick = { blePermLauncher.launch(Manifest.permission.BLUETOOTH_ADVERTISE) },
                                contentPadding = PaddingValues(0.dp),
                            ) { Text("Allow Nearby devices permission") }
                        }
                        if (homeSsid.isNotBlank() && !hasBgLoc) {
                            TextButton(
                                onClick = {
                                    if (!BleBeacon.hasFineLocation(context)) {
                                        fineLocLauncher.launch(
                                            arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION)
                                        )
                                    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                        bgLocLauncher.launch(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
                                    }
                                },
                                contentPadding = PaddingValues(0.dp),
                            ) { Text("Allow Location \"All the time\" (required to verify SSID in background)") }
                        }
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Speak replies", Modifier.weight(1f))
                    Switch(speak, { speak = it })
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Listen when the app opens", Modifier.weight(1f))
                    Switch(listenOnOpen, { listenOnOpen = it })
                }

                OutlinedButton(onClick = { showRooms = true }, modifier = Modifier.fillMaxWidth()) {
                    Text(if (vm.rooms.isEmpty()) "Set up rooms" else "Rooms (${vm.rooms.size})")
                }
                OutlinedButton(
                    onClick = { showFacts = true },
                    enabled = vm.token.isNotBlank(),
                    modifier = Modifier.fillMaxWidth(),
                ) { Text("House facts") }
                OutlinedButton(onClick = { showHomeAway = true }, modifier = Modifier.fillMaxWidth()) { Text("Home & Away") }

                HorizontalDivider()
                Text("Reply volume: at least ${volume.roundToInt()}%", style = MaterialTheme.typography.bodyMedium)
                Text(
                    "If the phone's media volume is lower, it's raised for the reply and put back after.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Slider(value = volume, onValueChange = { volume = it }, valueRange = 0f..100f, steps = 19)

                Text("Voice", style = MaterialTheme.typography.bodyMedium)
                Box {
                    OutlinedButton(onClick = { voiceMenu = true }, modifier = Modifier.fillMaxWidth()) {
                        Text(
                            vm.voices.firstOrNull { it.name == voice }?.label ?: "Phone default",
                            modifier = Modifier.weight(1f),
                            maxLines = 1,
                        )
                        Text("▾")
                    }
                    DropdownMenu(expanded = voiceMenu, onDismissRequest = { voiceMenu = false }) {
                        DropdownMenuItem(text = { Text("Phone default") }, onClick = { voice = ""; voiceMenu = false })
                        vm.voices.forEach { v ->
                            DropdownMenuItem(text = { Text(v.label) }, onClick = { voice = v.name; voiceMenu = false })
                        }
                    }
                }
                if (vm.voices.isEmpty()) {
                    Text(
                        "No other voices found. More can be installed in Android's text-to-speech settings.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                TextButton(onClick = { vm.testVoice(voice, volume.roundToInt()) }) { Text("Test voice and volume") }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Close") } },
    )
}
