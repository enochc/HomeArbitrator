package com.enoch.homevoice

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

/**
 * Edit the house facts the assistant answers from ("Trash day is Tuesday").
 * They live in a file on MeatHandler; saying "remember that ..." or
 * "forget ..." changes the same file.
 */
@Composable
fun FactsDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var text by remember { mutableStateOf("") }
    var max by remember { mutableIntStateOf(4000) }
    var status by remember { mutableStateOf("Loading…") }
    var loaded by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        try {
            val (facts, limit) = VoiceApi(vm.serverUrl, vm.token).getFacts()
            text = facts
            max = limit
            loaded = true
            status = ""
        } catch (e: Exception) {
            status = e.message ?: "Couldn't load the facts."
        }
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("House facts") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    "One fact per line. You can also say \"remember that…\", \"forget…\" or \"what do you remember\".",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                OutlinedTextField(
                    value = text,
                    onValueChange = { if (it.length <= max) text = it },
                    enabled = loaded,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 160.dp, max = 320.dp),
                    placeholder = { Text("- Trash day is Tuesday.") },
                    supportingText = { Text("${text.length} / $max") },
                )
                if (status.isNotEmpty()) Text(status, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
            }
        },
        confirmButton = {
            TextButton(enabled = loaded, onClick = {
                status = "Saving…"
                scope.launch {
                    status = try {
                        text = VoiceApi(vm.serverUrl, vm.token).putFacts(text)
                        "Saved. The assistant reads them within a minute."
                    } catch (e: Exception) {
                        e.message ?: "Couldn't save."
                    }
                }
            }) { Text("Save") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Close") } },
    )
}
