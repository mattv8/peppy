package dev.peppy.mobile.pluginrules

import android.Manifest
import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import dev.peppy.mobile.R

internal data class PluginRulesNotice(val key: PluginRuleEntryKey, val canHold: Boolean, val canRefuse: Boolean)

/**
 * Only the notification's non-exported alias may open an entry. The exported launcher component receives the same
 * extra from any installed app, so it is ignored there and Peppy opens normally.
 */
internal fun pluginRulesEntryFromTap(componentClassName: String?, extra: String?): PluginRuleEntryKey? {
    if (componentClassName != PluginRulesNotifier.ENTRY_ALIAS_CLASS) return null
    return extra?.let(::decodePluginRuleEntryKey)
}

/**
 * Posts the one-time notice that an entry can now hold or refuse texts you send. The text never carries plugin-supplied
 * values, has no action buttons, and is posted only when notifications are already granted.
 */
internal object PluginRulesNotifier {
    const val CHANNEL_ID = "plugin_rules"
    const val NOTIFICATION_ID = 4108

    /** Set on the intent that opens an entry's page from the notification. Value: "pluginId|writerDeviceId". */
    const val EXTRA_OPEN_PLUGIN_RULES = "dev.peppy.mobile.OPEN_PLUGIN_RULES"

    /** Non-exported activity-alias of MainActivity in the manifest; the only target that honours the extra. */
    const val ENTRY_ALIAS_CLASS = "dev.peppy.mobile.PluginRulesNotificationEntry"
    private const val ENTRY_IDENTITY_SCHEME = "peppy-plugin-rules"

    @SuppressLint("MissingPermission")
    fun post(context: Context, notice: PluginRulesNotice) {
        if (!notice.canHold && !notice.canRefuse) return
        // Never request POST_NOTIFICATIONS here; without a grant the Account row badge is the fallback.
        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) return
        val manager = context.getSystemService(NotificationManager::class.java)
        if (manager.getNotificationChannel(CHANNEL_ID) == null) {
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, context.getString(R.string.peppy_plugin_rules_notif_channel_name), NotificationManager.IMPORTANCE_DEFAULT)
                    .apply { description = context.getString(R.string.peppy_plugin_rules_notif_channel_desc) },
            )
        }
        val tag = notice.key.encoded()
        val intent = Intent()
            .setComponent(ComponentName(context, ENTRY_ALIAS_CLASS))
            .setData(entryIdentityUri(notice.key))
            .putExtra(EXTRA_OPEN_PLUGIN_RULES, tag)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        val pending = PendingIntent.getActivity(
            context,
            tag.hashCode(),
            intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val body = context.getString(R.string.peppy_plugin_rules_notif_body)
        val notification = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher_monochrome)
            .setContentTitle(context.getString(titleResource(notice)))
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .build()
        try {
            NotificationManagerCompat.from(context).notify(tag, NOTIFICATION_ID, notification)
        } catch (_: SecurityException) {
            // The permission was revoked between the check and the post; the Account row badge remains.
        }
    }

    /** Identity only: Android matches PendingIntents by data, so each entry gets its own. The key is never parsed from it. */
    private fun entryIdentityUri(key: PluginRuleEntryKey): Uri = Uri.Builder()
        .scheme(ENTRY_IDENTITY_SCHEME)
        .authority("entry")
        .appendPath(key.pluginId)
        .appendPath(key.writerDeviceId)
        .build()

    private fun titleResource(notice: PluginRulesNotice): Int = when {
        notice.canHold && notice.canRefuse -> R.string.peppy_plugin_rules_notif_title_both
        notice.canHold -> R.string.peppy_plugin_rules_notif_title_hold
        else -> R.string.peppy_plugin_rules_notif_title_refuse
    }
}
