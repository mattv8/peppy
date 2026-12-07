package dev.peppy.mobile.pluginrules

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginRulesModelTest {
    @Test fun entryKeyRoundTripsThroughTheNotificationExtra() {
        val key = PluginRuleEntryKey("pipe|plugin", "11111111-1111-4111-8111-111111111111")

        assertEquals(key, decodePluginRuleEntryKey(key.encoded()))
    }

    @Test fun malformedExtrasDecodeToNothing() {
        assertNull(decodePluginRuleEntryKey("no-separator"))
        assertNull(decodePluginRuleEntryKey("|writer"))
        assertNull(decodePluginRuleEntryKey("plugin|"))
    }

    @Test fun powerIsOnlyCountedForAValidSetWithASendRule() {
        val holding = entry(PluginRuleEntryStatus.ACTIVE, listOf(sendRule(PluginRuleAction.HOLD_SEND)))
        val invalid = entry(PluginRuleEntryStatus.INVALID, emptyList())
        val receiveOnly = entry(PluginRuleEntryStatus.ACTIVE, listOf(receiveRule()))

        assertTrue(holding.isPowered)
        assertTrue(holding.canHold)
        assertFalse(holding.canRefuse)
        assertFalse(invalid.isPowered)
        assertFalse(receiveOnly.isPowered)
        assertTrue(receiveOnly.hasReceiveRules)
    }

    @Test fun overLimitIsNotAValidSet() {
        assertFalse(entry(PluginRuleEntryStatus.OVER_LIMIT, listOf(sendRule(PluginRuleAction.REFUSE_SEND))).isValid)
    }

    @Test fun overLimitSetIsReadableButInvalidSetIsNot() {
        assertTrue(entry(PluginRuleEntryStatus.OVER_LIMIT, listOf(sendRule(PluginRuleAction.HOLD_SEND))).isReadable)
        assertTrue(entry(PluginRuleEntryStatus.ACTIVE, listOf(receiveRule())).isReadable)
        assertFalse(entry(PluginRuleEntryStatus.INVALID, emptyList()).isReadable)
    }

    @Test fun switchedOffSetIsStillValid() {
        assertTrue(entry(PluginRuleEntryStatus.SWITCHED_OFF, listOf(sendRule(PluginRuleAction.REFUSE_SEND))).isPowered)
    }

    @Test fun reportsMatchesOnlyWhenARuleRecordsIt() {
        val recording = receiveRule(actions = setOf(PluginRuleAction.ARCHIVE, PluginRuleAction.RECORD_MATCH))

        assertTrue(entry(PluginRuleEntryStatus.ACTIVE, listOf(recording)).reportsMatches)
        assertFalse(entry(PluginRuleEntryStatus.ACTIVE, listOf(receiveRule())).reportsMatches)
    }

    private fun entry(status: PluginRuleEntryStatus, rules: List<PluginRule>) = PluginRuleEntry(
        key = PluginRuleEntryKey("plugin", "writer"),
        pluginName = "Plugin",
        enabled = true,
        status = status,
        rules = rules,
        organized7d = 0L,
        held7d = 0L,
        refused7d = 0L,
        changedAtMs = null,
        unopenedSendPower = false,
    )

    private fun receiveRule(actions: Set<PluginRuleAction> = setOf(PluginRuleAction.ARCHIVE)) = PluginRule(
        id = "receive",
        trigger = PluginRuleTrigger.MESSAGE_RECEIVED,
        actions = actions,
        addresses = listOf("+1"),
        phrases = emptyList(),
        window = null,
        transports = emptySet(),
    )

    private fun sendRule(action: PluginRuleAction) = PluginRule(
        id = "send",
        trigger = PluginRuleTrigger.SEND_DISPATCH,
        actions = setOf(action),
        addresses = listOf("+1"),
        phrases = emptyList(),
        window = PluginRuleWindow(startMinute = 0, endMinute = 60, weekdays = emptySet()),
        transports = emptySet(),
    )
}
