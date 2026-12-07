package dev.peppy.mobile.pluginrules

import dev.peppy.mobile.gateway.GatewayAccountDevice
import java.text.DateFormatSymbols
import java.util.Locale

/** Catalog lookup by full key, such as `plugin_rules_from`. Returns the English template with `%n$s` placeholders. */
internal fun interface PluginRuleCopy {
    operator fun get(key: String): String
}

/**
 * Turns a rule into plain sentences. Every sentence comes from a catalog template. Plugin-supplied values are
 * inserted as arguments, never used as a template, and each one passes through [isolate] (bidi isolation on Android).
 */
internal class PluginRuleText(
    private val copy: PluginRuleCopy,
    private val is24Hour: Boolean,
    private val isolate: (String) -> String = { it },
) {
    fun label(rule: PluginRule, pluginName: String): String = when (rule.trigger) {
        PluginRuleTrigger.MESSAGE_RECEIVED -> receivedLabel(rule, pluginName)
        PluginRuleTrigger.SEND_DISPATCH -> sentLabel(rule, pluginName)
    }

    fun summary(rule: PluginRule, pluginName: String): String {
        val received = rule.trigger == PluginRuleTrigger.MESSAGE_RECEIVED
        val clauses = clauses(rule)
        val whenSentence = if (clauses.isEmpty()) null else fill(if (received) KEY_WHEN_RECEIVED else KEY_WHEN_SENT, clauses.joinToString(" "))
        val holdNote = if (PluginRuleAction.HOLD_SEND in rule.actions) rule.window?.let { fill(KEY_HOLD_NOTE, time(it.endMinute)) } else null
        val refuseNote = if (PluginRuleAction.REFUSE_SEND in rule.actions) copy[KEY_REFUSE_NOTE] else null
        val tellNote = if (PluginRuleAction.RECORD_MATCH in rule.actions && hasEffect(rule)) fill(KEY_TELL_NOTE, isolate(pluginName)) else null
        return listOfNotNull(whenSentence, holdNote, refuseNote, tellNote).joinToString(" ")
    }

    fun isShortened(rule: PluginRule): Boolean = addressList(rule)?.cut == true || phraseList(rule)?.cut == true

    /** The complete address and phrase lists, for the rule's (i). Null when nothing was shortened. */
    fun fullValues(rule: PluginRule): String? {
        if (!isShortened(rule)) return null
        val sections = buildList {
            if (addressList(rule)?.cut == true) {
                val header = if (rule.trigger == PluginRuleTrigger.MESSAGE_RECEIVED) KEY_VALUES_FROM else KEY_VALUES_TO
                add(section(header, rule.addresses.map { isolate(it.trim()) }))
            }
            if (phraseList(rule)?.cut == true) {
                add(section(KEY_VALUES_CONTAINING, rule.phrases.map { fill(KEY_QUOTED, isolate(it.trim())) }))
            }
        }
        return sections.joinToString("\n\n")
    }

    /** The set-up phrase for each entry. Entries that would read the same for one plugin also get the change date. */
    fun setUpPhrases(
        entries: List<PluginRuleEntry>,
        devices: List<GatewayAccountDevice>?,
        changedDate: (Long) -> String,
    ): Map<PluginRuleEntryKey, String> {
        val plain = entries.associate { it.key to setUpPhrase(it.key.writerDeviceId, devices) }
        val indistinct = entries
            .groupBy { it.pluginName to plain.getValue(it.key) }
            .filterValues { it.size > 1 }
            .values
            .flatten()
            .map { it.key }
            .toSet()
        return entries.associate { entry ->
            val phrase = plain.getValue(entry.key)
            val changedAt = entry.changedAtMs
            val resolved = if (entry.key in indistinct && changedAt != null) {
                fill(KEY_SET_UP_DATED, phrase, changedDate(changedAt))
            } else {
                phrase
            }
            entry.key to resolved
        }
    }

    fun setUpPhrase(writerDeviceId: String, devices: List<GatewayAccountDevice>?): String {
        val device = devices?.firstOrNull { it.id == writerDeviceId }
        return when {
            device == null -> copy[KEY_SET_UP_UNKNOWN]
            device.revoked -> copy[KEY_SET_UP_REMOVED]
            else -> fill(KEY_SET_UP, knownDeviceName(device) ?: copy[KEY_DEVICE_UNNAMED])
        }
    }

    /** The name of an active computer, bidi-isolated, or null when it is removed, unnamed or unknown. */
    fun computerName(writerDeviceId: String, devices: List<GatewayAccountDevice>?): String? {
        val device = devices?.firstOrNull { it.id == writerDeviceId } ?: return null
        return if (device.revoked) null else knownDeviceName(device)
    }

    private fun knownDeviceName(device: GatewayAccountDevice): String? =
        device.name?.takeIf { it.isNotBlank() }?.let(isolate)

    private fun receivedLabel(rule: PluginRule, pluginName: String): String {
        val effect = Triple(
            PluginRuleAction.MARK_SEEN in rule.actions,
            PluginRuleAction.PIN in rule.actions,
            PluginRuleAction.ARCHIVE in rule.actions,
        )
        val key = when (effect) {
            Triple(false, false, true) -> KEY_DO_ARCHIVE
            Triple(false, true, false) -> KEY_DO_PIN
            Triple(true, false, false) -> KEY_DO_READ
            Triple(true, false, true) -> KEY_DO_READ_ARCHIVE
            Triple(true, true, false) -> KEY_DO_READ_PIN
            Triple(false, true, true) -> KEY_DO_PIN_ARCHIVE
            Triple(true, true, true) -> KEY_DO_READ_PIN_ARCHIVE
            else -> null
        }
        return key?.let { copy[it] } ?: fill(KEY_DO_TELL_ONLY, isolate(pluginName))
    }

    private fun sentLabel(rule: PluginRule, pluginName: String): String = when {
        PluginRuleAction.HOLD_SEND in rule.actions -> copy[KEY_DO_HOLD]
        PluginRuleAction.REFUSE_SEND in rule.actions -> copy[KEY_DO_REFUSE]
        else -> fill(KEY_DO_TELL_ONLY, isolate(pluginName))
    }

    private fun hasEffect(rule: PluginRule): Boolean = rule.actions.any { it != PluginRuleAction.RECORD_MATCH }

    private fun clauses(rule: PluginRule): List<String> {
        val received = rule.trigger == PluginRuleTrigger.MESSAGE_RECEIVED
        return buildList {
            addressList(rule)?.let { add(fill(if (received) KEY_FROM else KEY_TO, it.text)) }
            phraseList(rule)?.let { add(fill(KEY_CONTAINING, it.text)) }
            if (!received && rule.transports.isNotEmpty()) add(fill(KEY_BY, transportList(rule.transports)))
            rule.window?.let { add(windowPhrase(it)) }
        }
    }

    private fun addressList(rule: PluginRule): ListedValues? =
        rule.addresses.takeIf { it.isNotEmpty() }?.let { orList(it.map(String::trim), ADDRESS_MAX_CHARS) { value -> value } }

    private fun phraseList(rule: PluginRule): ListedValues? =
        rule.phrases.takeIf { it.isNotEmpty() }?.let { orList(it.map(String::trim), PHRASE_MAX_CHARS) { value -> fill(KEY_QUOTED, value) } }

    private fun orList(values: List<String>, maxChars: Int, quote: (String) -> String): ListedValues {
        val shortened = values.map { shorten(it, maxChars) }
        val shown = shortened.take(2).map { quote(isolate(it.text)) }
        val text = when {
            values.size == 1 -> shown.single()
            values.size == 2 -> fill(KEY_LIST_OR, shown[0], shown[1])
            else -> {
                val more = values.size - 2
                fill(if (more == 1) KEY_LIST_MORE_ONE else KEY_LIST_MORE_MANY, shown[0], shown[1], more.toString())
            }
        }
        return ListedValues(text, cut = values.size > 2 || shortened.any { it.cut })
    }

    private fun transportList(transports: Set<PluginRuleTransport>): String =
        joinList(PluginRuleTransport.values().filter { it in transports }.map { copy[transportKey(it)] }, KEY_LIST_OR)

    private fun transportKey(transport: PluginRuleTransport): String = when (transport) {
        PluginRuleTransport.SMS -> KEY_TYPE_SMS
        PluginRuleTransport.MMS -> KEY_TYPE_MMS
        PluginRuleTransport.RCS -> KEY_TYPE_RCS
    }

    private fun windowPhrase(window: PluginRuleWindow): String {
        val start = time(window.startMinute)
        val end = time(window.endMinute)
        val times = if (window.startMinute < window.endMinute) {
            fill(KEY_BETWEEN, start, end)
        } else {
            fill(KEY_BETWEEN_OVERNIGHT, start, end)
        }
        return listOfNotNull(dayPhrase(window.weekdays), times).joinToString(" ")
    }

    private fun dayPhrase(days: Set<PluginRuleWeekday>): String? {
        val everyDay = PluginRuleWeekday.values().toSet()
        if (days.isEmpty() || days == everyDay) return null
        return when {
            days == WEEKDAYS -> copy[KEY_ON_WEEKDAYS]
            days == WEEKEND -> copy[KEY_ON_WEEKENDS]
            days.size == everyDay.size - 1 -> fill(KEY_EVERY_DAY_EXCEPT, dayName(everyDay.single { it !in days }))
            else -> fill(KEY_ON_DAYS, joinList(PluginRuleWeekday.values().filter { it in days }.map(::dayName), KEY_LIST_AND))
        }
    }

    private fun dayName(day: PluginRuleWeekday): String {
        val key = when (day) {
            PluginRuleWeekday.MON -> KEY_DAY_MON
            PluginRuleWeekday.TUE -> KEY_DAY_TUE
            PluginRuleWeekday.WED -> KEY_DAY_WED
            PluginRuleWeekday.THU -> KEY_DAY_THU
            PluginRuleWeekday.FRI -> KEY_DAY_FRI
            PluginRuleWeekday.SAT -> KEY_DAY_SAT
            PluginRuleWeekday.SUN -> KEY_DAY_SUN
        }
        return copy[key]
    }

    private fun time(minute: Int): String {
        val hour = minute / 60
        val clock = minute % 60
        val text = if (is24Hour) {
            String.format(Locale.ROOT, "%02d:%02d", hour, clock)
        } else {
            val hour12 = if (hour % 12 == 0) 12 else hour % 12
            val period = DateFormatSymbols.getInstance().amPmStrings[if (hour < 12) 0 else 1]
            String.format(Locale.ROOT, "%d:%02d %s", hour12, clock, period)
        }
        return isolate(text)
    }

    private fun joinList(items: List<String>, lastJoiner: String): String = when (items.size) {
        0 -> ""
        1 -> items.single()
        else -> fill(lastJoiner, items.dropLast(1).reduce { joined, item -> fill(KEY_LIST_COMMA, joined, item) }, items.last())
    }

    private fun section(header: String, lines: List<String>): String = (listOf(copy[header]) + lines).joinToString("\n")

    private fun fill(key: String, vararg args: String): String = fillTemplate(copy[key], args)

    private class ListedValues(val text: String, val cut: Boolean)

    private class ShortenedValue(val text: String, val cut: Boolean)

    private fun shorten(value: String, maxChars: Int): ShortenedValue {
        if (value.codePointCount(0, value.length) <= maxChars) return ShortenedValue(value, cut = false)
        val kept = value.offsetByCodePoints(0, maxChars - 1)
        return ShortenedValue(value.substring(0, kept) + ELLIPSIS, cut = true)
    }

    private companion object {
        const val ADDRESS_MAX_CHARS = 32
        const val PHRASE_MAX_CHARS = 40
        const val ELLIPSIS = "…"
        val WEEKDAYS: Set<PluginRuleWeekday> = setOf(
            PluginRuleWeekday.MON,
            PluginRuleWeekday.TUE,
            PluginRuleWeekday.WED,
            PluginRuleWeekday.THU,
            PluginRuleWeekday.FRI,
        )
        val WEEKEND: Set<PluginRuleWeekday> = setOf(PluginRuleWeekday.SAT, PluginRuleWeekday.SUN)

        const val KEY_WHEN_RECEIVED = "plugin_rules_when_received"
        const val KEY_WHEN_SENT = "plugin_rules_when_sent"
        const val KEY_FROM = "plugin_rules_from"
        const val KEY_TO = "plugin_rules_to"
        const val KEY_CONTAINING = "plugin_rules_containing"
        const val KEY_BY = "plugin_rules_by"
        const val KEY_QUOTED = "plugin_rules_quoted"
        const val KEY_BETWEEN = "plugin_rules_between"
        const val KEY_BETWEEN_OVERNIGHT = "plugin_rules_between_overnight"
        const val KEY_ON_WEEKDAYS = "plugin_rules_on_weekdays"
        const val KEY_ON_WEEKENDS = "plugin_rules_on_weekends"
        const val KEY_EVERY_DAY_EXCEPT = "plugin_rules_every_day_except"
        const val KEY_ON_DAYS = "plugin_rules_on_days"
        const val KEY_LIST_OR = "plugin_rules_list_or"
        const val KEY_LIST_COMMA = "plugin_rules_list_comma"
        const val KEY_LIST_AND = "plugin_rules_list_and"
        const val KEY_LIST_MORE_ONE = "plugin_rules_list_more_one"
        const val KEY_LIST_MORE_MANY = "plugin_rules_list_more_many"
        const val KEY_HOLD_NOTE = "plugin_rules_hold_note"
        const val KEY_REFUSE_NOTE = "plugin_rules_refuse_note"
        const val KEY_TELL_NOTE = "plugin_rules_tell_note"
        const val KEY_VALUES_FROM = "plugin_rules_values_from"
        const val KEY_VALUES_TO = "plugin_rules_values_to"
        const val KEY_VALUES_CONTAINING = "plugin_rules_values_containing"
        const val KEY_DO_ARCHIVE = "plugin_rules_do_archive"
        const val KEY_DO_PIN = "plugin_rules_do_pin"
        const val KEY_DO_READ = "plugin_rules_do_read"
        const val KEY_DO_READ_ARCHIVE = "plugin_rules_do_read_archive"
        const val KEY_DO_READ_PIN = "plugin_rules_do_read_pin"
        const val KEY_DO_PIN_ARCHIVE = "plugin_rules_do_pin_archive"
        const val KEY_DO_READ_PIN_ARCHIVE = "plugin_rules_do_read_pin_archive"
        const val KEY_DO_TELL_ONLY = "plugin_rules_do_tell_only"
        const val KEY_DO_HOLD = "plugin_rules_do_hold"
        const val KEY_DO_REFUSE = "plugin_rules_do_refuse"
        const val KEY_TYPE_SMS = "plugin_rules_type_sms"
        const val KEY_TYPE_MMS = "plugin_rules_type_mms"
        const val KEY_TYPE_RCS = "plugin_rules_type_rcs"
        const val KEY_DAY_MON = "plugin_rules_day_mon"
        const val KEY_DAY_TUE = "plugin_rules_day_tue"
        const val KEY_DAY_WED = "plugin_rules_day_wed"
        const val KEY_DAY_THU = "plugin_rules_day_thu"
        const val KEY_DAY_FRI = "plugin_rules_day_fri"
        const val KEY_DAY_SAT = "plugin_rules_day_sat"
        const val KEY_DAY_SUN = "plugin_rules_day_sun"
        const val KEY_SET_UP = "plugin_rules_set_up_on"
        const val KEY_SET_UP_REMOVED = "plugin_rules_set_up_on_removed"
        const val KEY_SET_UP_UNKNOWN = "plugin_rules_set_up_on_unknown"
        const val KEY_SET_UP_DATED = "plugin_rules_set_up_on_dated"
        const val KEY_DEVICE_UNNAMED = "devices_unnamed"
    }
}

private fun fillTemplate(template: String, args: Array<out String>): String =
    PLACEHOLDER_PATTERN.replace(template) { match -> args.getOrElse(match.groupValues[1].toInt() - 1) { "" } }

private val PLACEHOLDER_PATTERN = Regex("""%(\d+)\$[sd]""")
