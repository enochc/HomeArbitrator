package com.enoch.homevoice

import android.Manifest
import android.content.pm.PackageManager
import android.os.Bundle
import android.text.format.DateFormat
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import kotlin.math.roundToInt
import java.util.Date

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
    var showRoomCheck by remember { mutableStateOf(false) }
    var showRooms by remember { mutableStateOf(false) }
    var typed by remember { mutableStateOf("") }

    val micPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) vm.startListening(context)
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
        if (autoListen && vm.listenOnOpen && vm.token.isNotBlank()) listen()
    }

    Column(
        Modifier
            .fillMaxSize()
            .systemBarsPadding()
            .imePadding()
            .padding(16.dp)
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Home Voice", style = MaterialTheme.typography.headlineSmall)
                if (vm.rooms.isNotEmpty()) {
                    val g = vm.roomGuess
                    // Tapping the room line or its refresh button opens the Room Check dialog
                    // to run a live Wi-Fi scan and let you pick/update the room if it's wrong.
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.clickable { showRoomCheck = true },
                    ) {
                        // weight(fill = false) keeps a long line from pushing the button off screen.
                        Text(
                            if (vm.checkingRoom) "Room: checking…"
                            else "Room: " + (g?.room ?: "unknown") + (g?.let { " (${it.how})" } ?: "") +
                                (vm.roomCheckedAt?.let { " · " + DateFormat.getTimeFormat(context).format(Date(it)) } ?: ""),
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
                                else -> IconButton(onClick = { showRoomCheck = true }, modifier = Modifier.size(32.dp)) {
                                    Icon(Icons.Filled.Refresh, "Check or change room", Modifier.size(18.dp))
                                }
                            }
                        }
                    }
                }
            }
            IconButton(onClick = { showSettings = true }) { Icon(Icons.Filled.Settings, "Settings") }
        }

        LazyColumn(
            Modifier
                .weight(1f)
                .fillMaxWidth(),
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            items(vm.history) { e -> ExchangeCard(e, onRefresh = { vm.refreshAndRetry(e.you) }.takeIf { vm.phase == Phase.Idle }) }
        }

        Spacer(Modifier.height(12.dp))
        val status = when (vm.phase) {
            Phase.Listening -> vm.partial.ifEmpty { "Listening…" }
            Phase.Thinking -> "“${vm.partial}”  · ${vm.busyLabel.lowercase()}"
            Phase.Idle -> "Tap to talk"
        }
        Text(
            status,
            style = MaterialTheme.typography.bodyLarge,
            modifier = Modifier
                .fillMaxWidth()
                .padding(bottom = 12.dp),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            MicButton(vm.phase, vm.level) {
                when (vm.phase) {
                    Phase.Idle -> listen()
                    Phase.Listening -> vm.stopListening()
                    Phase.Thinking -> {}
                }
            }
        }

        Spacer(Modifier.height(12.dp))
        OutlinedTextField(
            value = typed,
            onValueChange = { typed = it },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            placeholder = { Text("Or type a command") },
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
            keyboardActions = KeyboardActions(onSend = { vm.sendText(typed); typed = "" }),
        )
    }

    if (showRoomCheck) {
        RoomCheckDialog(
            vm = vm,
            onManageRooms = {
                showRoomCheck = false
                showRooms = true
            },
            onDismiss = { showRoomCheck = false },
        )
    }
    if (showRooms) RoomsDialog(vm) { showRooms = false }
    if (showSettings) SettingsDialog(vm) { showSettings = false }
}

@Composable
private fun MicButton(phase: Phase, level: Float, onClick: () -> Unit) {
    val pulse by animateFloatAsState(if (phase == Phase.Listening) 1f + level * 0.25f else 1f, label = "pulse")
    val color = when (phase) {
        Phase.Idle -> MaterialTheme.colorScheme.primary
        Phase.Listening -> MaterialTheme.colorScheme.error
        Phase.Thinking -> MaterialTheme.colorScheme.tertiary
    }
    Box(
        Modifier
            .size(112.dp)
            .scale(pulse)
            .clip(CircleShape)
            .background(color)
            .clickable(enabled = phase != Phase.Thinking, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        if (phase == Phase.Thinking) {
            CircularProgressIndicator(color = MaterialTheme.colorScheme.onTertiary)
        } else {
            Text(
                if (phase == Phase.Listening) "Stop" else "Talk",
                color = MaterialTheme.colorScheme.onPrimary,
                fontWeight = FontWeight.Bold,
                style = MaterialTheme.typography.titleLarge,
            )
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
    var url by remember { mutableStateOf(vm.serverUrl) }
    var token by remember { mutableStateOf(vm.token) }
    var speak by remember { mutableStateOf(vm.speakReplies) }
    var listenOnOpen by remember { mutableStateOf(vm.listenOnOpen) }
    var volume by remember { mutableFloatStateOf(vm.replyVolume.toFloat()) }
    var voice by remember { mutableStateOf(vm.voiceName) }
    var voiceMenu by remember { mutableStateOf(false) }
    var showRooms by remember { mutableStateOf(false) }
    var showFacts by remember { mutableStateOf(false) }
    var showHomeAway by remember { mutableStateOf(false) }
    // Every change is saved as it's made, so there's nothing to confirm or
    // cancel: Close (or back, or tapping outside) just closes.
    LaunchedEffect(url, token, speak, listenOnOpen, volume, voice) {
        vm.saveSettings(url, token, speak, listenOnOpen, volume.roundToInt(), voice)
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
