package dev.peppy.mobile.pluginrules

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

internal data class PluginRuleEntryKey(val pluginId: String, val writerDeviceId: String)

internal enum class PluginRuleEntryStatus { ACTIVE, SWITCHED_OFF, INVALID, OVER_LIMIT }
internal enum class PluginRuleTrigger { MESSAGE_RECEIVED, SEND_DISPATCH }
internal enum class PluginRuleAction { ARCHIVE, PIN, MARK_SEEN, RECORD_MATCH, HOLD_SEND, REFUSE_SEND }
internal enum class PluginRuleWeekday { MON, TUE, WED, THU, FRI, SAT, SUN }
internal enum class PluginRuleTransport { SMS, MMS, RCS }

internal data class PluginRuleWindow(val startMinute: Int, val endMinute: Int, val weekdays: Set<PluginRuleWeekday>)

internal data class PluginRule(
    val id: String,
    val trigger: PluginRuleTrigger,
    val actions: Set<PluginRuleAction>,
    val addresses: List<String>,
    val phrases: List<String>,
    val window: PluginRuleWindow?,
    val transports: Set<PluginRuleTransport>,
)

internal data class PluginRuleEntry(
    val key: PluginRuleEntryKey,
    val pluginName: String,
    val enabled: Boolean,
    val status: PluginRuleEntryStatus,
    val rules: List<PluginRule>,
    val organized7d: Long,
    val held7d: Long,
    val refused7d: Long,
    val changedAtMs: Long?,
    val unopenedSendPower: Boolean,
)

internal data class PluginRulesOverview(val masterEnabled: Boolean, val entries: List<PluginRuleEntry>)

/** Every call may block on the core's lock: call from Dispatchers.IO only. */
internal interface PluginRulesPort {
    /** Null when the core cannot be opened (not enrolled, locked database). */
    fun overview(nowMs: Long): PluginRulesOverview?

    /** Writes, then returns the state read back. */
    fun setMasterEnabled(enabled: Boolean, nowMs: Long): PluginRulesOverview?

    fun setEntryEnabled(key: PluginRuleEntryKey, enabled: Boolean, nowMs: Long): PluginRulesOverview?

    fun markEntryOpened(key: PluginRuleEntryKey)
}

internal object UnavailablePluginRulesPort : PluginRulesPort {
    override fun overview(nowMs: Long): PluginRulesOverview? = null

    override fun setMasterEnabled(enabled: Boolean, nowMs: Long): PluginRulesOverview? = null

    override fun setEntryEnabled(key: PluginRuleEntryKey, enabled: Boolean, nowMs: Long): PluginRulesOverview? = null

    override fun markEntryOpened(key: PluginRuleEntryKey) = Unit
}

/** The app's port: unavailable until the application installs the core-backed port at start. */
internal object PluginRulesHost {
    @Volatile var port: PluginRulesPort = UnavailablePluginRulesPort

    fun installCorePort(context: Context) {
        port = CorePluginRulesPort(context.applicationContext)
    }
}

/** A set that the phone accepts: its status is active or switched off, not invalid or over the limit. */
internal val PluginRuleEntry.isValid: Boolean
    get() = status == PluginRuleEntryStatus.ACTIVE || status == PluginRuleEntryStatus.SWITCHED_OFF

/** A set whose rules the page may show: valid, or over the limit (its rules are kept but do not run). */
internal val PluginRuleEntry.isReadable: Boolean
    get() = status != PluginRuleEntryStatus.INVALID

internal val PluginRuleEntry.canHold: Boolean
    get() = rules.any { PluginRuleAction.HOLD_SEND in it.actions }

internal val PluginRuleEntry.canRefuse: Boolean
    get() = rules.any { PluginRuleAction.REFUSE_SEND in it.actions }

internal val PluginRuleEntry.reportsMatches: Boolean
    get() = rules.any { PluginRuleAction.RECORD_MATCH in it.actions }

internal val PluginRuleEntry.hasReceiveRules: Boolean
    get() = rules.any { it.trigger == PluginRuleTrigger.MESSAGE_RECEIVED }

/** A valid set with at least one rule that can hold or refuse texts you send. */
internal val PluginRuleEntry.isPowered: Boolean
    get() = isValid && (canHold || canRefuse)

/** Notification entry-key codec: the writer device id is a UUID, so the last separator is the boundary. */
internal fun PluginRuleEntryKey.encoded(): String = "$pluginId|$writerDeviceId"

internal fun decodePluginRuleEntryKey(text: String): PluginRuleEntryKey? {
    val separator = text.lastIndexOf('|')
    if (separator <= 0 || separator == text.length - 1) return null
    return PluginRuleEntryKey(text.substring(0, separator), text.substring(separator + 1))
}

internal sealed interface PluginRulesRoute {
    data object Closed : PluginRulesRoute

    data object Plugins : PluginRulesRoute

    data class Entry(val key: PluginRuleEntryKey) : PluginRulesRoute
}

/** One-shot request from a notification to open an entry's page; consumed by the Account tab. */
internal object PluginRulesOpenRequests {
    private val pending = MutableStateFlow<PluginRuleEntryKey?>(null)
    val state: StateFlow<PluginRuleEntryKey?> = pending.asStateFlow()

    fun request(key: PluginRuleEntryKey) {
        pending.value = key
    }

    fun consume() {
        pending.value = null
    }
}
