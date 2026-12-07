package dev.peppy.mobile.pluginrules

import android.content.Context
import dev.peppy.mobile.gateway.NativeGateway
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativePhoneRule
import uniffi.peppy_mobile_bindings.NativePhoneRuleEntry
import uniffi.peppy_mobile_bindings.NativePhoneRuleWindow
import uniffi.peppy_mobile_bindings.NativePhoneRulesNotice
import uniffi.peppy_mobile_bindings.NativePhoneRulesOverview

/** The core-backed port. Each call opens the client, so it runs on Dispatchers.IO and never on the main thread. */
internal class CorePluginRulesPort(private val context: Context) : PluginRulesPort {
    override fun overview(nowMs: Long): PluginRulesOverview? =
        withCore { it.phoneRulesOverview(nowMs).toPluginRulesOverview() }

    override fun setMasterEnabled(enabled: Boolean, nowMs: Long): PluginRulesOverview? = withCore {
        it.setPhoneRulesMasterEnabled(enabled)
        it.phoneRulesOverview(nowMs).toPluginRulesOverview()
    }

    override fun setEntryEnabled(key: PluginRuleEntryKey, enabled: Boolean, nowMs: Long): PluginRulesOverview? = withCore {
        it.setPhoneRuleEntryEnabled(key.pluginId, key.writerDeviceId, enabled)
        it.phoneRulesOverview(nowMs).toPluginRulesOverview()
    }

    override fun markEntryOpened(key: PluginRuleEntryKey) {
        withCore { it.markPhoneRuleEntryOpened(key.pluginId, key.writerDeviceId) }
    }

    private fun <T> withCore(block: (NativeClient) -> T): T? {
        val client = NativeGateway.open(context) ?: return null
        return try {
            block(client)
        } catch (_: MobileBindingsException) {
            null
        }
    }
}

internal fun NativePhoneRulesNotice.toPluginRulesNotice(): PluginRulesNotice = PluginRulesNotice(
    key = PluginRuleEntryKey(pluginId, writerDeviceId),
    canHold = canHold,
    canRefuse = canRefuse,
)

internal fun NativePhoneRulesOverview.toPluginRulesOverview(): PluginRulesOverview =
    PluginRulesOverview(masterEnabled, entries.map { it.toPluginRuleEntry() })

internal fun NativePhoneRuleEntry.toPluginRuleEntry(): PluginRuleEntry {
    val mapped = pluginRuleEntryStatus(status)
    return PluginRuleEntry(
        key = PluginRuleEntryKey(pluginId, writerDeviceId),
        pluginName = pluginName,
        enabled = enabled,
        status = mapped,
        rules = if (mapped == PluginRuleEntryStatus.INVALID) emptyList() else rules.map { it.toPluginRule() },
        organized7d = organized7d.toLong(),
        held7d = held7d.toLong(),
        refused7d = refused7d.toLong(),
        changedAtMs = changedAtMs,
        unopenedSendPower = unopenedSendPower,
    )
}

/** Unknown statuses fail closed as invalid, so a newer core value never runs rules on this phone. */
internal fun pluginRuleEntryStatus(value: String): PluginRuleEntryStatus = when (value) {
    "active" -> PluginRuleEntryStatus.ACTIVE
    "switched_off" -> PluginRuleEntryStatus.SWITCHED_OFF
    "over_limit" -> PluginRuleEntryStatus.OVER_LIMIT
    else -> PluginRuleEntryStatus.INVALID
}

internal fun NativePhoneRule.toPluginRule(): PluginRule = PluginRule(
    id = id,
    trigger = PluginRuleTrigger.valueOf(trigger.name),
    actions = actions.map { PluginRuleAction.valueOf(it.name) }.toSet(),
    addresses = addresses,
    phrases = phrases,
    window = window?.toPluginRuleWindow(),
    transports = transports.map { PluginRuleTransport.valueOf(it.name) }.toSet(),
)

internal fun NativePhoneRuleWindow.toPluginRuleWindow(): PluginRuleWindow = PluginRuleWindow(
    startMinute = startMinute.toInt(),
    endMinute = endMinute.toInt(),
    weekdays = weekdays.map { PluginRuleWeekday.valueOf(it.name) }.toSet(),
)
