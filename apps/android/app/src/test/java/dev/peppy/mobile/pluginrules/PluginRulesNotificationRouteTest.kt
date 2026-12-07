package dev.peppy.mobile.pluginrules

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PluginRulesNotificationRouteTest {
    private val key = PluginRuleEntryKey("mailer", "11111111-1111-4111-8111-111111111111")

    @Test fun notificationAliasWithAValidKeyOpensThatEntry() {
        assertEquals(key, pluginRulesEntryFromTap(PluginRulesNotifier.ENTRY_ALIAS_CLASS, key.encoded()))
    }

    @Test fun exportedLauncherIgnoresTheExtra() {
        assertNull(pluginRulesEntryFromTap(MAIN_ACTIVITY_CLASS, key.encoded()))
    }

    @Test fun notificationAliasWithAMalformedKeyOpensNothing() {
        assertNull(pluginRulesEntryFromTap(PluginRulesNotifier.ENTRY_ALIAS_CLASS, "mailer"))
    }

    @Test fun intentWithoutAComponentOpensNothing() {
        assertNull(pluginRulesEntryFromTap(null, key.encoded()))
    }

    @Test fun notificationAliasWithoutAnExtraOpensNothing() {
        assertNull(pluginRulesEntryFromTap(PluginRulesNotifier.ENTRY_ALIAS_CLASS, null))
    }

    private companion object {
        const val MAIN_ACTIVITY_CLASS = "dev.peppy.mobile.MainActivity"
    }
}
