package com.enoch.homevoice

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.SizeF
import android.widget.RemoteViews

/**
 * Home screen push-to-talk button. Tapping it opens [ListenActivity], a small
 * card over the home screen that listens, sends the words to MeatHandler and
 * speaks the reply. The wide version also shows the last reply.
 */
class PttWidget : AppWidgetProvider() {

    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        refresh(context)
    }

    companion object {
        private const val PREFS = "homevoice"
        private const val KEY_STATUS = "widget_status"

        /** Show [status] on every widget and remember it for the next redraw. */
        fun setStatus(context: Context, status: String) {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(KEY_STATUS, status).apply()
            refresh(context)
        }

        fun refresh(context: Context) {
            val manager = AppWidgetManager.getInstance(context)
            val ids = manager.getAppWidgetIds(ComponentName(context, PttWidget::class.java))
            if (ids.isEmpty()) return
            val status = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .getString(KEY_STATUS, null) ?: context.getString(R.string.widget_idle)
            ids.forEach { manager.updateAppWidget(it, views(context, status)) }
        }

        private fun views(context: Context, status: String): RemoteViews {
            val talk = PendingIntent.getActivity(
                context, 0,
                Intent(context, ListenActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            fun build(layout: Int) = RemoteViews(context.packageName, layout).apply {
                setOnClickPendingIntent(android.R.id.background, talk)
                if (layout == R.layout.widget_ptt) setTextViewText(R.id.widget_status, status)
            }
            // Android 12+ picks the layout that fits the widget's current size:
            // just the mic at 1x1, mic plus last reply when wider.
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                RemoteViews(
                    mapOf(
                        SizeF(40f, 40f) to build(R.layout.widget_ptt_small),
                        SizeF(140f, 40f) to build(R.layout.widget_ptt),
                    )
                )
            } else {
                build(R.layout.widget_ptt)
            }
        }
    }
}
