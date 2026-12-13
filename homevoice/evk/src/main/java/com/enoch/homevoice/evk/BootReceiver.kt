package com.enoch.homevoice.evk

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Starts [LlmService] when the board boots and after the app is updated. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED -> LlmService.start(context)
        }
    }
}
