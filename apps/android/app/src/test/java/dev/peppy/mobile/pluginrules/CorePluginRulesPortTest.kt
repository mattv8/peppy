package dev.peppy.mobile.pluginrules

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.peppy_mobile_bindings.NativePhoneRule
import uniffi.peppy_mobile_bindings.NativePhoneRuleAction
import uniffi.peppy_mobile_bindings.NativePhoneRuleEntry
import uniffi.peppy_mobile_bindings.NativePhoneRuleTransport
import uniffi.peppy_mobile_bindings.NativePhoneRuleTrigger
import uniffi.peppy_mobile_bindings.NativePhoneRuleWeekday
import uniffi.peppy_mobile_bindings.NativePhoneRuleWindow
import uniffi.peppy_mobile_bindings.NativePhoneRulesNotice

class CorePluginRulesPortTest {
    private val writer = "0f0e0d0c-0b0a-4908-8706-050403020100"

    @Test fun everyTriggerActionTransportAndWeekdayMapsByName() {
        val rule = NativePhoneRule(
            id = "rule-one",
            trigger = NativePhoneRuleTrigger.SEND_DISPATCH,
            actions = NativePhoneRuleAction.entries,
            addresses = listOf("+15550001111"),
            phrases = listOf("code"),
            window = NativePhoneRuleWindow(
                startMinute = 540u,
                endMinute = 1020u,
                weekdays = NativePhoneRuleWeekday.entries,
            ),
            transports = NativePhoneRuleTransport.entries,
        )

        val mapped = rule.toPluginRule()

        assertEquals(PluginRuleTrigger.SEND_DISPATCH, mapped.trigger)
        assertEquals(PluginRuleAction.entries.toSet(), mapped.actions)
        assertEquals(PluginRuleTransport.entries.toSet(), mapped.transports)
        assertEquals(PluginRuleWeekday.entries.toSet(), mapped.window!!.weekdays)
        assertEquals(PluginRuleWindow(540, 1020, PluginRuleWeekday.entries.toSet()), mapped.window)
        assertEquals(listOf("+15550001111"), mapped.addresses)
        assertEquals(listOf("code"), mapped.phrases)
    }

    @Test fun messageRuleWithoutConditionsHasEmptyConditionFields() {
        val mapped = NativePhoneRule(
            id = "archive",
            trigger = NativePhoneRuleTrigger.MESSAGE_RECEIVED,
            actions = listOf(NativePhoneRuleAction.ARCHIVE),
            addresses = emptyList(),
            phrases = emptyList(),
            window = null,
            transports = emptyList(),
        ).toPluginRule()

        assertEquals(PluginRuleTrigger.MESSAGE_RECEIVED, mapped.trigger)
        assertEquals(setOf(PluginRuleAction.ARCHIVE), mapped.actions)
        assertTrue(mapped.addresses.isEmpty())
        assertTrue(mapped.phrases.isEmpty())
        assertNull(mapped.window)
        assertTrue(mapped.transports.isEmpty())
    }

    @Test fun knownStatusesMapAndUnknownStatusFailsClosedAsInvalid() {
        assertEquals(PluginRuleEntryStatus.ACTIVE, pluginRuleEntryStatus("active"))
        assertEquals(PluginRuleEntryStatus.SWITCHED_OFF, pluginRuleEntryStatus("switched_off"))
        assertEquals(PluginRuleEntryStatus.OVER_LIMIT, pluginRuleEntryStatus("over_limit"))
        assertEquals(PluginRuleEntryStatus.INVALID, pluginRuleEntryStatus("invalid"))
        assertEquals(PluginRuleEntryStatus.INVALID, pluginRuleEntryStatus("from_a_newer_core"))
    }

    @Test fun unknownStatusDropsItsRulesSoNothingRuns() {
        val entry = entry(status = "from_a_newer_core", rules = listOf(rule(NativePhoneRuleAction.REFUSE_SEND))).toPluginRuleEntry()

        assertEquals(PluginRuleEntryStatus.INVALID, entry.status)
        assertTrue(entry.rules.isEmpty())
    }

    @Test fun entryKeepsIdentityCountersAndSendPower() {
        val entry = entry(status = "active", rules = listOf(rule(NativePhoneRuleAction.HOLD_SEND))).toPluginRuleEntry()

        assertEquals(PluginRuleEntryKey("plugin.one", writer), entry.key)
        assertEquals("Plugin One", entry.pluginName)
        assertEquals(PluginRuleEntryStatus.ACTIVE, entry.status)
        assertEquals(3L, entry.organized7d)
        assertEquals(2L, entry.held7d)
        assertEquals(1L, entry.refused7d)
        assertEquals(1_700_000_000_000L, entry.changedAtMs)
        assertTrue(entry.unopenedSendPower)
        assertTrue(entry.isPowered)
    }

    @Test fun noticeMapsItsKeyAndPowers() {
        val notice = NativePhoneRulesNotice(pluginId = "plugin.one", writerDeviceId = writer, canHold = true, canRefuse = false)
            .toPluginRulesNotice()

        assertEquals(PluginRulesNotice(PluginRuleEntryKey("plugin.one", writer), canHold = true, canRefuse = false), notice)
    }

    private fun rule(action: NativePhoneRuleAction) = NativePhoneRule(
        id = "rule-one",
        trigger = NativePhoneRuleTrigger.SEND_DISPATCH,
        actions = listOf(action),
        addresses = emptyList(),
        phrases = emptyList(),
        window = null,
        transports = emptyList(),
    )

    private fun entry(status: String, rules: List<NativePhoneRule>) = NativePhoneRuleEntry(
        pluginId = "plugin.one",
        pluginName = "Plugin One",
        writerDeviceId = writer,
        logicalRevision = 4uL,
        enabled = true,
        status = status,
        rules = rules,
        organized7d = 3uL,
        held7d = 2uL,
        refused7d = 1uL,
        changedAtMs = 1_700_000_000_000L,
        unopenedSendPower = true,
    )
}
