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
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle

/**
 * Arriving, leaving and "almost home" run in Home Assistant, driven by the
 * official Home Assistant app's location tracking. This screen doesn't track
 * anything itself: it opens the right pages in the Home Assistant app, and
 * copies the ready-made arrive/leave automations for pasting.
 */
@Composable
fun HomeAwayDialog(onDismiss: () -> Unit) {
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
                        "Sign in with ${HomeAssistantApp.EXTERNAL_URL} and allow location \"All the time\".",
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
                LinkButton("Automations", installed) { message = HomeAssistantApp.open(context, "config/automation/dashboard") }
                automations.forEach { (name, yaml) ->
                    OutlinedButton(
                        onClick = {
                            HomeAssistantApp.copy(context, name, yaml)
                            message = "Copied \"$name\". In Home Assistant: Automations > Create automation > Create new " +
                                "automation > ⋮ > Edit in YAML, paste, and replace person.enoch with your person."
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) { Text("Copy \"$name\" automation") }
                }

                if (message.isNotEmpty()) {
                    Text(message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Done") } },
    )
}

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
    /** MeatHandler's HTTPS front for Home Assistant, reachable at home and away. */
    const val EXTERNAL_URL = "https://meathandler.ddns.net:8444"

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

    /**
     * The automations from homevoice/home-assistant/arrive-leave.yaml, packed
     * into the app as an asset: (alias, YAML) for each "---" separated part.
     */
    fun automations(context: Context): List<Pair<String, String>> = runCatching {
        val text = context.assets.open("arrive-leave.yaml").bufferedReader().use { it.readText() }
        text.split(Regex("(?m)^---\\s*$"))
            .map { it.trim() }
            .mapNotNull { part ->
                val alias = Regex("(?m)^alias:\\s*\"?([^\"\\n]+)\"?").find(part)?.groupValues?.get(1)?.trim()
                // Drop the explanation comments before the first key.
                val body = part.lines().dropWhile { it.isBlank() || it.trimStart().startsWith("#") }.joinToString("\n")
                if (alias != null && body.isNotBlank()) alias to body + "\n" else null
            }
    }.getOrDefault(emptyList())

    fun copy(context: Context, label: String, text: String) {
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(label, text))
    }
}
