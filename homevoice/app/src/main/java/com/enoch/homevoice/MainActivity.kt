package com.enoch.homevoice

import android.Manifest
import android.content.pm.PackageManager
import android.os.Bundle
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
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat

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
            Text("Home Voice", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
            IconButton(onClick = { showSettings = true }) { Icon(Icons.Filled.Settings, "Settings") }
        }

        LazyColumn(
            Modifier
                .weight(1f)
                .fillMaxWidth(),
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            items(vm.history) { ExchangeCard(it) }
        }

        Spacer(Modifier.height(12.dp))
        val status = when (vm.phase) {
            Phase.Listening -> vm.partial.ifEmpty { "Listening…" }
            Phase.Thinking -> "“${vm.partial}”  · thinking…"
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
private fun ExchangeCard(e: Exchange) {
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
        }
    }
}

@Composable
private fun SettingsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    var url by remember { mutableStateOf(vm.serverUrl) }
    var token by remember { mutableStateOf(vm.token) }
    var speak by remember { mutableStateOf(vm.speakReplies) }
    var listenOnOpen by remember { mutableStateOf(vm.listenOnOpen) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Settings") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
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
            }
        },
        confirmButton = {
            TextButton(onClick = { vm.saveSettings(url, token, speak, listenOnOpen); onDismiss() }) { Text("Save") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
