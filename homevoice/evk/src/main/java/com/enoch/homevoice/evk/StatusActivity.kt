package com.enoch.homevoice.evk

import android.app.Activity
import android.content.Context
import android.graphics.Typeface
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.format.DateUtils
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.File

/**
 * Status screen for the EVK. Opening it (or `am start`) also starts the
 * service, which matters once: Android doesn't deliver the boot broadcast to
 * an app that has never been opened.
 */
class StatusActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private lateinit var status: TextView
    private lateinit var log: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        LlmService.start(this)
        val pad = (16 * resources.displayMetrics.density).toInt()
        status = TextView(this).apply { textSize = 20f; setPadding(0, 0, 0, pad) }
        log = TextView(this).apply { typeface = Typeface.MONOSPACE; textSize = 11f }
        val restart = Button(this).apply {
            text = "Restart server"
            setOnClickListener { LlmService.start(this@StatusActivity, restart = true) }
        }
        setContentView(ScrollView(this).apply {
            addView(LinearLayout(this@StatusActivity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(pad, pad, pad, pad)
                addView(TextView(this@StatusActivity).apply { text = "HomeVoice LLM"; textSize = 26f })
                addView(status)
                addView(restart)
                addView(TextView(this@StatusActivity).apply { text = "\nserver.log (last lines)"; textSize = 14f })
                addView(log)
            })
        })
    }

    override fun onResume() {
        super.onResume()
        refresh.run()
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    private val refresh = object : Runnable {
        override fun run() {
            val p = getSharedPreferences(LlmService.STATUS_PREFS, Context.MODE_PRIVATE)
            val at = p.getLong("at", 0)
            val ago = if (at > 0) " (" + DateUtils.getRelativeTimeSpanString(at) + ")" else ""
            status.text = (p.getString("status", "Not started") ?: "") + ago
            log.text = File(filesDir, "server.log").takeIf { it.exists() }
                ?.readLines()?.takeLast(25)?.joinToString("\n") ?: "(no log yet)"
            handler.postDelayed(this, 2_000)
        }
    }
}
