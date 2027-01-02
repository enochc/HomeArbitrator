package com.enoch.arbitrator

import android.content.Context
import android.util.Log
import java.io.File

/**
 * Warnings from the background services, for the app's log page as well as
 * logcat. They run without the Rust side, so they keep a small file of their
 * own, which the page reads and clears (src/applog.rs has the format).
 */
object AppLog {
    private const val FILE = "log-phone.txt"
    private const val MAX_BYTES = 32 * 1024
    private const val MAX_TEXT = 400

    fun warn(context: Context, tag: String, text: String) {
        Log.w(tag, text)
        runCatching { add(File(context.filesDir, FILE), System.currentTimeMillis(), tag, text) }
    }

    @Synchronized
    internal fun add(file: File, atMs: Long, tag: String, text: String) {
        val clean = text.take(MAX_TEXT).map { if (it.isISOControl()) ' ' else it }.joinToString("")
        if (file.length() > MAX_BYTES) {
            // The newer half, from a line's start.
            val kept = file.readText().takeLast(MAX_BYTES / 2).substringAfter('\n')
            file.writeText(kept)
        }
        file.appendText("$atMs\tWARN\t$tag\t$clean\n")
    }
}
