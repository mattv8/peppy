package dev.peppy.mobile.pluginrules

import android.Manifest
import android.app.Application
import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.R
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class PluginRulesNotifierTest {
    private val context: Context = ApplicationProvider.getApplicationContext()
    private val key = PluginRuleEntryKey("mailer", "11111111-1111-4111-8111-111111111111")

    @Test fun postsNothingWithoutNotificationPermission() {
        PluginRulesNotifier.post(context, PluginRulesNotice(key, canHold = true, canRefuse = false))

        assertTrue(postedNotifications().isEmpty())
    }

    @Test fun postsNothingWhenThePluginHasNoSendPower() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)

        PluginRulesNotifier.post(context, PluginRulesNotice(key, canHold = false, canRefuse = false))

        assertTrue(postedNotifications().isEmpty())
    }

    @Test fun postsOneGenericNoticeWithoutActionButtonsForHoldAndRefuse() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)

        PluginRulesNotifier.post(context, PluginRulesNotice(key, canHold = true, canRefuse = true))

        val posted = postedNotifications().single()
        assertEquals(context.getString(R.string.peppy_plugin_rules_notif_title_both), posted.extras.getCharSequence(Notification.EXTRA_TITLE).toString())
        assertEquals(context.getString(R.string.peppy_plugin_rules_notif_body), posted.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
        assertTrue(posted.actions.isNullOrEmpty())
    }

    @Test fun titleNamesOnlyTheSinglePowerThatIsNew() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)

        PluginRulesNotifier.post(context, PluginRulesNotice(key, canHold = false, canRefuse = true))

        val posted = postedNotifications().single()
        assertEquals(context.getString(R.string.peppy_plugin_rules_notif_title_refuse), posted.extras.getCharSequence(Notification.EXTRA_TITLE).toString())
    }

    @Test fun tappingOpensTheEntryThroughItsEncodedKey() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)

        PluginRulesNotifier.post(context, PluginRulesNotice(key, canHold = true, canRefuse = false))

        val tap = postedNotifications().single().contentIntent
        val opened: Intent = shadowOf(tap).savedIntent
        assertEquals(PluginRulesNotifier.ENTRY_ALIAS_CLASS, opened.component?.className)
        assertTrue(shadowOf(tap).isImmutable)
        assertEquals(key.encoded(), opened.getStringExtra(PluginRulesNotifier.EXTRA_OPEN_PLUGIN_RULES))
        assertEquals(key, decodePluginRuleEntryKey(opened.getStringExtra(PluginRulesNotifier.EXTRA_OPEN_PLUGIN_RULES)!!))
        assertTrue(postedNotifications().single().actions.isNullOrEmpty())
    }

    @Test fun collidingEntryKeysGetSeparateTapTargets() {
        shadowOf(context as Application).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        val writer = "11111111-1111-4111-8111-111111111111"
        val first = PluginRuleEntryKey("x.an", writer)
        val second = PluginRuleEntryKey("x.c0", writer)
        assertEquals(first.encoded().hashCode(), second.encoded().hashCode())

        PluginRulesNotifier.post(context, PluginRulesNotice(first, canHold = true, canRefuse = false))
        PluginRulesNotifier.post(context, PluginRulesNotice(second, canHold = true, canRefuse = false))

        val opened = postedNotifications().map { shadowOf(it.contentIntent).savedIntent }
        assertEquals(2, opened.size)
        assertFalse(opened[0].filterEquals(opened[1]))
        assertEquals(setOf(first, second), opened.map { decodePluginRuleEntryKey(it.getStringExtra(PluginRulesNotifier.EXTRA_OPEN_PLUGIN_RULES)!!) }.toSet())
    }

    private fun postedNotifications(): List<Notification> {
        val manager = context.getSystemService(NotificationManager::class.java)
        return shadowOf(manager).allNotifications
    }
}
