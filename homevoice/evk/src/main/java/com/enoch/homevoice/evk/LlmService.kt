package com.enoch.homevoice.evk

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/**
 * Keeps llama-server running on the EVK.
 *
 * Starts at boot (see [BootReceiver]), runs the server as a child process and
 * starts it again if it ever exits, waiting a little longer after each quick
 * failure. Status goes to the notification and to [STATUS_PREFS] for
 * [StatusActivity]; the server's own output goes to files/server.log.
 *
 * The model must be at files/model.gguf. evk/llm-setup.sh puts it there.
 */
class LlmService : Service() {
    @Volatile private var running = false
    @Volatile private var process: Process? = null
    private var worker: Thread? = null
    private var wakeLock: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, "LLM server", NotificationManager.IMPORTANCE_LOW))
        val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        startForeground(NOTIFICATION_ID, notification("Starting…"), type)
        // The board is mains powered; keep the CPU from sleeping under the server.
        wakeLock = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "homevoice:llm").apply { acquire() }
        running = true
        worker = thread(name = "llama-supervisor") { supervise() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_RESTART) process?.destroy() // supervisor starts it again
        return START_STICKY
    }

    override fun onDestroy() {
        running = false
        process?.destroy()
        worker?.interrupt()
        wakeLock?.takeIf { it.isHeld }?.release()
        status("Stopped")
        super.onDestroy()
    }

    private fun supervise() {
        var backoff = MIN_BACKOFF_MS
        while (running) {
            val model = File(filesDir, MODEL_FILE)
            if (!model.exists()) {
                status("Model missing: ${model.path}. Run evk/llm-setup.sh.")
                if (!pause(30_000)) return
                continue
            }
            val bin = File(applicationInfo.nativeLibraryDir, "libllama_server.so")
            val args = listOf(
                bin.path, "-m", model.path,
                "--host", "0.0.0.0", "--port", PORT.toString(),
                "-t", "4", "-c", "4096", "--no-webui",
            )
            status("Loading ${model.length() / 1_000_000} MB model…")
            val started = SystemClock.elapsedRealtime()
            val p = try {
                ProcessBuilder(args)
                    .redirectErrorStream(true)
                    .redirectOutput(File(filesDir, "server.log"))
                    .start()
            } catch (e: Exception) {
                status("Could not start llama-server: ${e.message}")
                if (!pause(60_000)) return
                continue
            }
            process = p
            thread(name = "llama-health") { waitUntilReady(p) }
            val code = p.waitFor()
            process = null
            if (!running) return

            // A server that ran for a while and then died gets a quick restart;
            // one that keeps failing at startup backs off up to a minute.
            if (SystemClock.elapsedRealtime() - started > 5 * 60_000) backoff = MIN_BACKOFF_MS
            status("llama-server exited ($code), restarting in ${backoff / 1000} s")
            if (!pause(backoff)) return
            backoff = (backoff * 2).coerceAtMost(MAX_BACKOFF_MS)
        }
    }

    private fun waitUntilReady(p: Process) {
        while (running && p.isAlive) {
            if (healthy()) {
                status("Ready on port $PORT")
                return
            }
            if (!pause(2_000)) return
        }
    }

    private fun healthy(): Boolean = try {
        val c = URL("http://127.0.0.1:$PORT/health").openConnection() as HttpURLConnection
        c.connectTimeout = 2_000
        c.readTimeout = 2_000
        try { c.responseCode == 200 } finally { c.disconnect() }
    } catch (_: Exception) {
        false
    }

    /** Sleep, returning false if the service is stopping. */
    private fun pause(ms: Long): Boolean = try {
        Thread.sleep(ms)
        running
    } catch (_: InterruptedException) {
        false
    }

    private fun status(text: String) {
        getSharedPreferences(STATUS_PREFS, Context.MODE_PRIVATE).edit()
            .putString("status", text).putLong("at", System.currentTimeMillis()).apply()
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, notification(text))
    }

    private fun notification(text: String): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, StatusActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL)
            .setContentTitle("HomeVoice LLM")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentIntent(open)
            .setOngoing(true)
            .build()
    }

    companion object {
        /** From homevoice.llmPort in local.properties (see evk/build.gradle.kts). */
        const val PORT = BuildConfig.LLM_PORT
        const val MODEL_FILE = "model.gguf"
        const val STATUS_PREFS = "llm_status"
        const val ACTION_RESTART = "com.enoch.homevoice.evk.RESTART"
        private const val CHANNEL = "llm"
        private const val NOTIFICATION_ID = 1
        private const val MIN_BACKOFF_MS = 5_000L
        private const val MAX_BACKOFF_MS = 60_000L

        fun start(context: Context, restart: Boolean = false) {
            val i = Intent(context, LlmService::class.java)
            if (restart) i.action = ACTION_RESTART
            context.startForegroundService(i)
        }
    }
}
