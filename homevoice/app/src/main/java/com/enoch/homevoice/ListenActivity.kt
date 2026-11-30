package com.enoch.homevoice

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import kotlinx.coroutines.delay

/**
 * The card the widget opens: starts listening straight away, sends what it
 * heard, speaks the reply and closes itself. Tap outside it to cancel.
 */
class ListenActivity : ComponentActivity() {
    private val vm: VoiceViewModel by viewModels()

    private val micPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) vm.startListening(this) else finish()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            val scheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()
            MaterialTheme(colorScheme = scheme) { ListenCard(vm, onOpenApp = ::openApp, onDone = ::finish) }
        }
        if (savedInstanceState == null) listen()
    }

    /** Tapping the widget again while the card is open starts a new command. */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (vm.phase == Phase.Idle) listen()
    }

    override fun onStop() {
        super.onStop()
        // Leaving the card (home button, another app) cancels it; it can't
        // listen from the background anyway.
        vm.cancelListening()
        if (!isChangingConfigurations) finish()
    }

    private fun listen() {
        when {
            vm.token.isBlank() -> {} // the card shows a button to open settings
            ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED ->
                vm.startListening(this)
            else -> micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    private fun openApp() {
        startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        finish()
    }
}

@Composable
private fun ListenCard(vm: VoiceViewModel, onOpenApp: () -> Unit, onDone: () -> Unit) {
    val startCount = remember { vm.history.size }
    val reply = vm.history.firstOrNull().takeIf { vm.history.size > startCount }
    var started by remember { mutableStateOf(false) }
    if (vm.phase != Phase.Idle) started = true

    // Close once the command is done and the reply has been spoken. A short
    // pause leaves time to read it; tapping the card keeps it open.
    var keepOpen by remember { mutableStateOf(false) }
    LaunchedEffect(started, vm.phase, vm.speaking, keepOpen) {
        // A reply that offers a device refresh stays up so the button can be tapped.
        if (started && vm.phase == Phase.Idle && !vm.speaking && !keepOpen && reply?.canRefresh != true) {
            delay(if (reply == null) 800 else 1800)
            onDone()
        }
    }

    Box(
        Modifier
            .fillMaxSize()
            .clickable(interactionSource = remember { MutableInteractionSource() }, indication = null, onClick = onDone),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Card(
            modifier = Modifier
                .padding(16.dp)
                .navigationBarsPadding()
                .fillMaxWidth()
                .clickable(interactionSource = remember { MutableInteractionSource() }, indication = null) { keepOpen = true },
            shape = RoundedCornerShape(28.dp),
            colors = CardDefaults.cardColors(containerColor = Color.Transparent),
        ) {
            Row(
                Modifier
                    .background(Brush.linearGradient(listOf(Color(0xFF2E1065), Color(0xFF3730A3), Color(0xFF0E7490))))
                    .padding(18.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                MicBubble(vm.phase, vm.level) {
                    when (vm.phase) {
                        Phase.Idle -> if (vm.token.isNotBlank()) { keepOpen = false; started = false; vm.startListening(it) }
                        Phase.Listening -> vm.stopListening()
                        Phase.Thinking -> {}
                    }
                }
                Spacer(Modifier.width(16.dp))
                Column(Modifier.weight(1f)) {
                    val white = Color.White
                    when {
                        vm.token.isBlank() -> {
                            Text("Add the server token in the app first.", color = white)
                            TextButton(onClick = onOpenApp) { Text("Open Home Voice", color = Color(0xFF67E8F9)) }
                        }
                        vm.phase == Phase.Listening ->
                            Text(vm.partial.ifEmpty { "Listening…" }, color = white, style = MaterialTheme.typography.titleMedium)
                        vm.phase == Phase.Thinking -> {
                            Text("“${vm.partial}”", color = white.copy(alpha = 0.8f), style = MaterialTheme.typography.bodyMedium)
                            Text(vm.busyLabel, color = white, style = MaterialTheme.typography.titleMedium)
                        }
                        reply != null -> {
                            if (reply.you.isNotEmpty()) {
                                val where = reply.room?.let { " · $it" }.orEmpty()
                                Text("“${reply.you}”$where", color = white.copy(alpha = 0.8f), style = MaterialTheme.typography.bodyMedium)
                            }
                            Text(
                                reply.reply,
                                color = if (reply.ok) white else Color(0xFFFCA5A5),
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold,
                            )
                            if (reply.canRefresh && reply.you.isNotEmpty()) {
                                TextButton(
                                    onClick = { keepOpen = false; vm.refreshAndRetry(reply.you) },
                                    contentPadding = PaddingValues(0.dp),
                                ) { Text(stringResource(R.string.refresh_and_retry), color = Color(0xFF67E8F9)) }
                            }
                        }
                        else -> Text("Tap the mic to talk", color = white, style = MaterialTheme.typography.titleMedium)
                    }
                }
            }
        }
    }
}

@Composable
private fun MicBubble(phase: Phase, level: Float, onClick: (android.content.Context) -> Unit) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val pulse by animateFloatAsState(if (phase == Phase.Listening) 1f + level * 0.3f else 1f, label = "pulse")
    val ring = when (phase) {
        Phase.Listening -> Color(0xFFF87171)
        Phase.Thinking -> Color(0xFFFCD34D)
        Phase.Idle -> Color(0xFF67E8F9)
    }
    Box(
        Modifier
            .size(64.dp)
            .scale(pulse)
            .clip(CircleShape)
            .background(ring.copy(alpha = 0.35f))
            .padding(4.dp)
            .clip(CircleShape)
            .background(Color.White.copy(alpha = 0.18f))
            .clickable { onClick(context) },
        contentAlignment = Alignment.Center,
    ) {
        if (phase == Phase.Thinking) {
            CircularProgressIndicator(color = Color.White, strokeWidth = 3.dp, modifier = Modifier.size(28.dp))
        } else {
            Icon(painterResource(R.drawable.ic_mic), contentDescription = "Talk", tint = Color.White, modifier = Modifier.size(34.dp))
        }
    }
}
