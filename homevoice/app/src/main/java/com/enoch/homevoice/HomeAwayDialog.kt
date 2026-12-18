package com.enoch.homevoice

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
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
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter

/**
 * Arriving, leaving and "almost home" run in Home Assistant, driven by the
 * official Home Assistant app's location tracking. This screen doesn't track
 * anything itself: it opens the right pages in the Home Assistant app, and
 * installs the ready-made arrive/leave automations through MeatHandler.
 */
@Composable
fun HomeAwayDialog(vm: VoiceViewModel, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var installed by remember { mutableStateOf(HomeAssistantApp.installed(context)) }
    var message by remember { mutableStateOf("") }
    // Re-check when coming back from the Play Store.
    LaunchedEffect(lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { installed = HomeAssistantApp.installed(context) }
    }
    val automations = remember { HomeAssistantApp.automations(context) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Home & Away") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    "Arriving, leaving and \"almost home\" alerts run in Home Assistant, using the Home Assistant " +
                        "app's location tracking. These open the right places in that app.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (!installed) {
                    Button(onClick = { HomeAssistantApp.install(context) }, modifier = Modifier.fillMaxWidth()) {
                        Text("Install the Home Assistant app")
                    }
                    Text(
                        "Sign in with ${HomeAssistantApp.EXTERNAL_URL.ifEmpty { "MeatHandler's Home Assistant address" }} and allow location \"All the time\".",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }

                Section("1. Your phone's location")
                LinkButton("Location settings in the Home Assistant app", installed) {
                    message = HomeAssistantApp.open(context, "_my_redirect/companion_app")
                }
                Hint("Turn on location tracking (background location \"All the time\") and let it ignore battery optimization.")

                Section("2. Where home is")
                LinkButton("Zones (home pin and radius)", installed) { message = HomeAssistantApp.open(context, "config/zone") }
                Hint("A bigger radius fires \"arriving\" earlier when you drive up.")

                Section("3. Distance and direction")
                LinkButton("Add Proximity", installed) {
                    message = HomeAssistantApp.open(context, "_my_redirect/config_flow_start?domain=proximity")
                }
                Hint("Pick the Home zone and your person; tolerance about 50 m. Gives you a distance-to-home sensor and a direction of travel (towards / away).")
                LinkButton("Proximity sensors", installed) {
                    message = HomeAssistantApp.open(context, "config/integrations/integration/proximity")
                }

                Section("4. What happens")
                Hint("HomeVoice's automations, installed in Home Assistant through MeatHandler.")
                automations.forEach { a ->
                    AutomationRow(vm, a, installed) { message = it }
                }
                LinkButton("All automations", installed) { message = HomeAssistantApp.open(context, "config/automation/dashboard") }

                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Done") } },
    )
}

/**
 * One automation: its state in Home Assistant and buttons to install, switch
 * on or off, run, open in Home Assistant's editor, or remove it.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AutomationRow(vm: VoiceViewModel, a: HomeAssistantApp.Automation, haApp: Boolean, say: (String) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var status by remember { mutableStateOf<AutomationStatus?>(null) }
    var error by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(true) }
    var confirmRemove by remember { mutableStateOf(false) }
    val api = remember(vm.serverUrl, vm.token) { VoiceApi(vm.serverUrl, vm.token) }

    fun act(done: String? = null, call: suspend () -> AutomationStatus) {
        busy = true
        error = ""
        confirmRemove = false
        scope.launch {
            try {
                val s = call()
                // on/off/run don't compare, so keep what the last check found.
                status = if (s.same == null && s.installed) s.copy(same = status?.same) else s
                done?.let(say)
            } catch (e: Exception) {
                error = e.message ?: "That didn't work."
            } finally {
                busy = false
            }
        }
    }
    LaunchedEffect(a.id) { act { api.compareAutomation(a.id, a.yaml) } }

    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(a.name, fontWeight = FontWeight.SemiBold)
                    Text(
                        statusLine(status, busy),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                val s = status
                if (s != null && s.installed) {
                    Switch(
                        checked = s.on,
                        enabled = !busy,
                        onCheckedChange = { on -> act { api.automationOp(a.id, if (on) "on" else "off") } },
                    )
                }
            }
            if (a.description.isNotEmpty()) Hint(a.description)
            if (status?.same == false) {
                Text(
                    "Home Assistant's copy is different from HomeVoice's (edited there, or HomeVoice has a newer one). " +
                        "Updating replaces the edits.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.tertiary,
                )
            }
            if (error.isNotEmpty()) {
                Text(error, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
            }
            val s = status
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                when {
                    s == null && error.isNotEmpty() -> TextButton(enabled = !busy, onClick = {
                        act { api.compareAutomation(a.id, a.yaml) }
                    }) { Text("Try again") }
                    s == null -> {}
                    !s.installed -> Button(enabled = !busy, onClick = {
                        act("Installed \"${a.name}\".") { api.installAutomation(a.id, a.yaml) }
                    }) { Text("Install") }
                    else -> {
                        if (s.same == false) {
                            Button(enabled = !busy, onClick = {
                                act("Updated \"${a.name}\".") { api.installAutomation(a.id, a.yaml) }
                            }) { Text("Update") }
                        }
                        TextButton(enabled = !busy, onClick = {
                            act("Ran \"${a.name}\" now.") { api.automationOp(a.id, "run") }
                        }) { Text("Run now") }
                        TextButton(onClick = {
                            say(HomeAssistantApp.open(context, "config/automation/edit/${a.id}"))
                        }) { Text(if (haApp) "Edit" else "Edit (in the browser)") }
                        if (confirmRemove) {
                            Button(
                                enabled = !busy,
                                colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error),
                                onClick = { act("Removed \"${a.name}\".") { api.removeAutomation(a.id) } },
                            ) { Text("Remove from Home Assistant") }
                            TextButton(onClick = { confirmRemove = false }) { Text("Keep") }
                        } else {
                            TextButton(enabled = !busy, onClick = { confirmRemove = true }) { Text("Remove") }
                        }
                    }
                }
                TextButton(onClick = {
                    HomeAssistantApp.copy(context, a.name, a.yaml)
                    say("Copied \"${a.name}\" as YAML.")
                }) { Text("Copy YAML") }
            }
        }
    }
}

private fun statusLine(s: AutomationStatus?, busy: Boolean): String = when {
    s == null -> if (busy) "Checking Home Assistant…" else "Couldn't check"
    !s.installed -> "Not installed"
    else -> buildString {
        append(if (s.on) "On" else "Off")
        append(", ")
        append(s.lastTriggered?.let { "last ran ${friendlyTime(it)}" } ?: "hasn't run yet")
        if (busy) append(" …")
    }
}

private fun friendlyTime(iso: String): String = runCatching {
    OffsetDateTime.parse(iso).atZoneSameInstant(ZoneId.systemDefault())
        .format(DateTimeFormatter.ofPattern("MMM d, h:mm a"))
}.getOrDefault(iso)

@Composable
private fun Section(title: String) {
    Spacer(Modifier.height(4.dp))
    Text(title, fontWeight = FontWeight.SemiBold, style = MaterialTheme.typography.titleSmall)
}

@Composable
private fun Hint(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun LinkButton(label: String, installed: Boolean, onClick: () -> Unit) {
    // Without the app the link opens Home Assistant in the browser instead.
    TextButton(onClick = onClick, contentPadding = PaddingValues(horizontal = 0.dp)) {
        Text(if (installed) label else "$label (in the browser)")
    }
}

/** Talking to the official Home Assistant Android app. */
object HomeAssistantApp {
    private val PACKAGES = listOf("io.homeassistant.companion.android", "io.homeassistant.companion.android.minimal")
    /**
     * MeatHandler's HTTPS front for Home Assistant, reachable at home and
     * away. Set at build time from homevoice.haUrl in local.properties.
     */
    const val EXTERNAL_URL = BuildConfig.HA_URL

    fun installed(context: Context): Boolean = PACKAGES.any {
        try {
            context.packageManager.getPackageInfo(it, 0)
            true
        } catch (_: PackageManager.NameNotFoundException) {
            false
        }
    }

    /**
     * Open a Home Assistant page: in the app through its
     * homeassistant://navigate/ link, or in the browser if the app isn't
     * there. Returns a line to show, or "".
     */
    fun open(context: Context, path: String): String {
        val sep = if ('?' in path) '&' else '?'
        val app = Intent(Intent.ACTION_VIEW, Uri.parse("homeassistant://navigate/$path${sep}server=default"))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (installed(context)) {
            try {
                context.startActivity(app)
                return ""
            } catch (_: ActivityNotFoundException) {
                // fall through to the browser
            }
        }
        return try {
            context.startActivity(
                Intent(Intent.ACTION_VIEW, Uri.parse("$EXTERNAL_URL/$path")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            )
            if (installed(context)) "The Home Assistant app didn't take the link, so it opened in the browser." else ""
        } catch (_: ActivityNotFoundException) {
            "No app can open $EXTERNAL_URL/$path"
        }
    }

    fun install(context: Context) {
        val id = PACKAGES.first()
        try {
            context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse("market://details?id=$id")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (_: ActivityNotFoundException) {
            context.startActivity(
                Intent(Intent.ACTION_VIEW, Uri.parse("https://play.google.com/store/apps/details?id=$id")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            )
        }
    }

    /** One automation from the packed YAML file. [id] always starts with homevoice_. */
    data class Automation(val id: String, val name: String, val description: String, val yaml: String)

    /**
     * The automations from homevoice/home-assistant/arrive-leave.yaml, packed
     * into the app as an asset, one for each "---" separated part.
     */
    fun automations(context: Context): List<Automation> = runCatching {
        val text = context.assets.open("arrive-leave.yaml").bufferedReader().use { it.readText() }
        fun key(part: String, k: String) =
            Regex("(?m)^$k:\\s*\"?([^\"\\n]+)\"?").find(part)?.groupValues?.get(1)?.trim()
        text.split(Regex("(?m)^---\\s*$"))
            .map { it.trim() }
            .mapNotNull { part ->
                val alias = key(part, "alias") ?: return@mapNotNull null
                // Drop the explanation comments before the first key.
                val body = part.lines().dropWhile { it.isBlank() || it.trimStart().startsWith("#") }.joinToString("\n")
                val id = key(part, "id")?.takeIf { it.startsWith("homevoice_") }
                    ?: ("homevoice_" + alias.lowercase().replace(Regex("[^a-z0-9]+"), "_").trim('_'))
                if (body.isBlank()) null else Automation(id, alias, key(part, "description").orEmpty(), body + "\n")
            }
    }.getOrDefault(emptyList())

    fun copy(context: Context, label: String, text: String) {
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(label, text))
    }
}
