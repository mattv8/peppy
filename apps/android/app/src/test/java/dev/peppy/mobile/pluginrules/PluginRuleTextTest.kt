package dev.peppy.mobile.pluginrules

import dev.peppy.mobile.gateway.GatewayAccountDevice
import java.io.File
import java.text.DateFormatSymbols
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginRuleTextTest {
    private val copy = PluginRuleCopy { key -> englishStrings.getValue(key) }
    private val text24 = PluginRuleText(copy, is24Hour = true)
    private val text12 = PluginRuleText(copy, is24Hour = false)
    private val am = DateFormatSymbols.getInstance().amPmStrings[0]
    private val pm = DateFormatSymbols.getInstance().amPmStrings[1]

    private fun receivedRule(
        actions: Set<PluginRuleAction>,
        addresses: List<String> = emptyList(),
        phrases: List<String> = emptyList(),
        window: PluginRuleWindow? = null,
    ) = PluginRule("rule", PluginRuleTrigger.MESSAGE_RECEIVED, actions, addresses, phrases, window, emptySet())

    private fun sentRule(
        actions: Set<PluginRuleAction>,
        addresses: List<String> = emptyList(),
        phrases: List<String> = emptyList(),
        window: PluginRuleWindow? = null,
        transports: Set<PluginRuleTransport> = emptySet(),
    ) = PluginRule("rule", PluginRuleTrigger.SEND_DISPATCH, actions, addresses, phrases, window, transports)

    private fun window(start: Int, end: Int, vararg days: PluginRuleWeekday) = PluginRuleWindow(start, end, days.toSet())

    private fun at(hour: Int, minute: Int = 0) = hour * 60 + minute

    @Test fun receivedLabelsNameEachEffectCombination() {
        val tell = "Quiet Hours"
        assertEquals("Archives the conversation", text24.label(receivedRule(setOf(PluginRuleAction.ARCHIVE)), tell))
        assertEquals("Pins the conversation", text24.label(receivedRule(setOf(PluginRuleAction.PIN)), tell))
        assertEquals("Marks it as read", text24.label(receivedRule(setOf(PluginRuleAction.MARK_SEEN)), tell))
        assertEquals(
            "Marks it as read and archives the conversation",
            text24.label(receivedRule(setOf(PluginRuleAction.MARK_SEEN, PluginRuleAction.ARCHIVE)), tell),
        )
        assertEquals(
            "Marks it as read and pins the conversation",
            text24.label(receivedRule(setOf(PluginRuleAction.MARK_SEEN, PluginRuleAction.PIN)), tell),
        )
        assertEquals(
            "Pins and archives the conversation",
            text24.label(receivedRule(setOf(PluginRuleAction.PIN, PluginRuleAction.ARCHIVE)), tell),
        )
        assertEquals(
            "Marks it as read, pins and archives the conversation",
            text24.label(receivedRule(setOf(PluginRuleAction.MARK_SEEN, PluginRuleAction.PIN, PluginRuleAction.ARCHIVE)), tell),
        )
    }

    @Test fun recordMatchNeverChangesAnEffectLabelAndAloneOnlyTells() {
        assertEquals("Archives the conversation", text24.label(receivedRule(setOf(PluginRuleAction.ARCHIVE, PluginRuleAction.RECORD_MATCH)), "Quiet Hours"))
        assertEquals("Tells Quiet Hours", text24.label(receivedRule(setOf(PluginRuleAction.RECORD_MATCH)), "Quiet Hours"))
    }

    @Test fun sentLabelsSayHoldOrRefuse() {
        assertEquals("Holds the text", text24.label(sentRule(setOf(PluginRuleAction.HOLD_SEND, PluginRuleAction.RECORD_MATCH)), "Quiet Hours"))
        assertEquals("Doesn't send the text", text24.label(sentRule(setOf(PluginRuleAction.REFUSE_SEND)), "Quiet Hours"))
    }

    @Test fun holdSummaryGivesTheWindowEndHoldNoteAndTellNote() {
        val rule = sentRule(
            setOf(PluginRuleAction.HOLD_SEND, PluginRuleAction.RECORD_MATCH),
            addresses = listOf("+1 555 0100"),
            window = window(at(22), at(1)),
        )

        assertEquals(
            "When you send a text to +1 555 0100 between 10:00 $pm and 1:00 $am the next day. " +
                "Held texts go out soon after 1:00 $am. Quiet Hours is told each time.",
            text12.summary(rule, "Quiet Hours"),
        )
    }

    @Test fun refuseSummaryAddsTheNotSentNote() {
        val rule = sentRule(setOf(PluginRuleAction.REFUSE_SEND), phrases = listOf("sorry"))

        assertEquals("When you send a text containing “sorry”. It shows as “Not sent”.", text24.summary(rule, "Quiet Hours"))
    }

    @Test fun receivedSummaryWithTwoAddressesWeekdaysAndOvernightWindow() {
        val rule = receivedRule(
            setOf(PluginRuleAction.ARCHIVE),
            addresses = listOf("+1 555 0100", "+1 555 0101"),
            window = window(at(22), at(7), PluginRuleWeekday.MON, PluginRuleWeekday.TUE, PluginRuleWeekday.WED, PluginRuleWeekday.THU, PluginRuleWeekday.FRI),
        )

        assertEquals(
            "When a text arrives from +1 555 0100 or +1 555 0101 on weekdays between 10:00 $pm and 7:00 $am the next day.",
            text12.summary(rule, "Quiet Hours"),
        )
    }

    @Test fun phraseConditionQuotesEachPhraseAndJoinsWithOr() {
        val rule = receivedRule(setOf(PluginRuleAction.MARK_SEEN, PluginRuleAction.ARCHIVE), phrases = listOf("unsubscribe", "promo"))

        assertEquals("When a text arrives containing “unsubscribe” or “promo”.", text24.summary(rule, "Quiet Hours"))
        assertFalse(text24.isShortened(rule))
        assertNull(text24.fullValues(rule))
    }

    @Test fun sentSummaryNamesEveryConditionInFixedOrder() {
        val rule = sentRule(
            setOf(PluginRuleAction.HOLD_SEND),
            addresses = listOf("Work", "Ana", "Bo", "Cy", "Di"),
            phrases = listOf("sorry"),
            window = window(at(22), at(23, 30), PluginRuleWeekday.FRI),
            transports = setOf(PluginRuleTransport.SMS, PluginRuleTransport.MMS),
        )

        assertEquals(
            "When you send a text to Work, Ana or 3 more containing “sorry” by SMS or MMS on Fridays between 22:00 and 23:30. " +
                "Held texts go out soon after 23:30.",
            text24.summary(rule, "Quiet Hours"),
        )
    }

    @Test fun threeTransportsAreAllShownWithCommaAndOr() {
        val rule = sentRule(
            setOf(PluginRuleAction.HOLD_SEND),
            addresses = listOf("+1"),
            window = window(at(9), at(10)),
            transports = setOf(PluginRuleTransport.SMS, PluginRuleTransport.MMS, PluginRuleTransport.RCS),
        )

        assertEquals(
            "When you send a text to +1 by SMS, MMS or RCS between 09:00 and 10:00. Held texts go out soon after 10:00.",
            text24.summary(rule, "Quiet Hours"),
        )
    }

    @Test fun twelveHourSettingFormatsWindowTimes() {
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("+1"), window = window(at(22, 0), at(23, 30)))

        assertEquals("When a text arrives from +1 between 10:00 $pm and 11:30 $pm.", text12.summary(rule, "Quiet Hours"))
        assertEquals("When a text arrives from +1 between 22:00 and 23:30.", text24.summary(rule, "Quiet Hours"))
    }

    @Test fun weekdayPhrasesCoverEveryDaySetShape() {
        fun summaryOn(vararg days: PluginRuleWeekday): String = text24.summary(
            receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("+1"), window = window(at(9), at(10), *days)),
            "Quiet Hours",
        )
        val everyDay = PluginRuleWeekday.values()

        assertEquals("When a text arrives from +1 between 09:00 and 10:00.", summaryOn())
        assertEquals("When a text arrives from +1 between 09:00 and 10:00.", summaryOn(*everyDay))
        assertEquals("When a text arrives from +1 on weekdays between 09:00 and 10:00.", summaryOn(*everyDay.take(5).toTypedArray()))
        assertEquals("When a text arrives from +1 on weekends between 09:00 and 10:00.", summaryOn(PluginRuleWeekday.SAT, PluginRuleWeekday.SUN))
        assertEquals(
            "When a text arrives from +1 every day except Wednesdays between 09:00 and 10:00.",
            summaryOn(*everyDay.filterNot { it == PluginRuleWeekday.WED }.toTypedArray()),
        )
        assertEquals(
            "When a text arrives from +1 on Mondays, Wednesdays and Fridays between 09:00 and 10:00.",
            summaryOn(PluginRuleWeekday.FRI, PluginRuleWeekday.MON, PluginRuleWeekday.WED),
        )
    }

    @Test fun twoHundredAddressesShowTwoAndCountTheRestAndKeepEveryValueInTheFullList() {
        val addresses = (1..200).map { "+1555%07d".format(it) }
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = addresses)

        assertEquals("When a text arrives from +15550000001, +15550000002 or 198 more.", text24.summary(rule, "Quiet Hours"))
        assertTrue(text24.isShortened(rule))
        val lines = text24.fullValues(rule)!!.lines()
        assertEquals("From", lines.first())
        assertEquals(200, lines.drop(1).size)
        assertEquals(addresses, lines.drop(1))
    }

    @Test fun oneMoreUsesTheSingularTemplate() {
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("+1", "+2", "+3"))

        assertEquals("When a text arrives from +1, +2 or 1 more.", text24.summary(rule, "Quiet Hours"))
    }

    @Test fun longPhraseIsCutInTheSummaryAndGivenInFull() {
        val phrase = "a".repeat(120)
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), phrases = listOf(phrase))

        assertEquals("When a text arrives containing “${"a".repeat(39)}…”.", text24.summary(rule, "Quiet Hours"))
        assertTrue(text24.isShortened(rule))
        assertEquals("Containing\n“$phrase”", text24.fullValues(rule))
    }

    @Test fun longAddressIsCutAndFullValuesRestoreIt() {
        val address = "x".repeat(40)
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf(address))

        assertEquals("When a text arrives from ${"x".repeat(31)}….", text24.summary(rule, "Quiet Hours"))
        assertEquals("From\n$address", text24.fullValues(rule))
    }

    @Test fun pluginNameAndConditionValuesAreShownLiterally() {
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("%2\$s"))

        assertEquals("When a text arrives from %2\$s.", text24.summary(rule, "Tricky %1\$s <b>x</b>"))
        assertEquals("Tells Tricky %1\$s <b>x</b>", text24.label(receivedRule(setOf(PluginRuleAction.RECORD_MATCH)), "Tricky %1\$s <b>x</b>"))
    }

    @Test fun twelveHourClockShowsNoonAndMidnightAsTwelve() {
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("+1"), window = window(at(0, 0), at(12, 0)))

        assertEquals("When a text arrives from +1 between 12:00 $am and 12:00 $pm.", text12.summary(rule, "Quiet Hours"))
    }

    @Test fun shortenNeverSplitsASurrogatePair() {
        val phrase = "a".repeat(38) + "\uD83D\uDE00" + "bbbb"
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), phrases = listOf(phrase))

        assertEquals("When a text arrives containing “${"a".repeat(38)}\uD83D\uDE00…”.", text24.summary(rule, "Quiet Hours"))
    }

    @Test fun addressesAreTrimmedBeforeTheyAreShown() {
        val rule = receivedRule(setOf(PluginRuleAction.ARCHIVE), addresses = listOf("  +1 555  "))

        assertEquals("When a text arrives from +1 555.", text24.summary(rule, "Quiet Hours"))
    }

    @Test fun tellNoteAppearsOnlyAlongsideAnEffect() {
        val withEffect = receivedRule(setOf(PluginRuleAction.ARCHIVE, PluginRuleAction.RECORD_MATCH), phrases = listOf("promo"))
        val tellOnly = receivedRule(setOf(PluginRuleAction.RECORD_MATCH), phrases = listOf("promo"))

        assertEquals("When a text arrives containing “promo”. Quiet Hours is told each time.", text24.summary(withEffect, "Quiet Hours"))
        assertEquals("When a text arrives containing “promo”.", text24.summary(tellOnly, "Quiet Hours"))
    }

    @Test fun setUpPhraseNamesTheKnownComputerAndHandlesRemovedUnnamedAndUnknown() {
        val devices = listOf(
            device("known", name = "Office Mac"),
            device("removed", name = "Old", revoked = true),
            device("unnamed", name = null),
        )

        assertEquals("Set up on Office Mac", text24.setUpPhrase("known", devices))
        assertEquals("Set up on a removed computer", text24.setUpPhrase("removed", devices))
        assertEquals("Set up on Unnamed device", text24.setUpPhrase("unnamed", devices))
        assertEquals("Set up on another computer", text24.setUpPhrase("missing", devices))
        assertEquals("Set up on another computer", text24.setUpPhrase("known", null))
    }

    @Test fun computerNameIsOnlyKnownNamesOfActiveDevices() {
        val devices = listOf(device("known", name = "Office Mac"), device("removed", name = "Old", revoked = true), device("unnamed", name = null))

        assertEquals("Office Mac", text24.computerName("known", devices))
        assertNull(text24.computerName("removed", devices))
        assertNull(text24.computerName("unnamed", devices))
        assertNull(text24.computerName("known", null))
    }

    @Test fun setUpPhrasesAddTheChangeDateOnlyWhenTwoEntriesWouldReadTheSame() {
        val entries = listOf(
            entry("Plugin", "a", changedAtMs = 1_000L),
            entry("Plugin", "b", changedAtMs = 2_000L),
            entry("Other", "c", changedAtMs = 3_000L),
        )

        val phrases = text24.setUpPhrases(entries, devices = listOf(device("c", name = "Desk")), changedDate = { "Dec 6" })

        assertEquals("Set up on another computer, changed Dec 6", phrases.getValue(PluginRuleEntryKey("plugin-Plugin", "a")))
        assertEquals("Set up on another computer, changed Dec 6", phrases.getValue(PluginRuleEntryKey("plugin-Plugin", "b")))
        assertEquals("Set up on Desk", phrases.getValue(PluginRuleEntryKey("plugin-Other", "c")))
    }

    @Test fun setUpPhrasesStayPlainWhenTheDateIsUnknown() {
        val entries = listOf(entry("Plugin", "a", changedAtMs = null), entry("Plugin", "b", changedAtMs = null))

        val phrases = text24.setUpPhrases(entries, devices = null, changedDate = { "Dec 6" })

        assertEquals("Set up on another computer", phrases.getValue(PluginRuleEntryKey("plugin-Plugin", "a")))
        assertEquals("Set up on another computer", phrases.getValue(PluginRuleEntryKey("plugin-Plugin", "b")))
    }

    private fun device(id: String, name: String?, revoked: Boolean = false) =
        GatewayAccountDevice(id = id, role = "gateway", revoked = revoked, keyEpoch = 1L, name = name)

    private fun entry(plugin: String, writer: String, changedAtMs: Long?) = PluginRuleEntry(
        key = PluginRuleEntryKey("plugin-$plugin", writer),
        pluginName = plugin,
        enabled = true,
        status = PluginRuleEntryStatus.ACTIVE,
        rules = emptyList(),
        organized7d = 0L,
        held7d = 0L,
        refused7d = 0L,
        changedAtMs = changedAtMs,
        unopenedSendPower = false,
    )

    private companion object {
        /** Reads the English catalog strings that the Android build generates, so the sentences are checked against them. */
        val englishStrings: Map<String, String> by lazy {
            val xml = File("src/main/res/values/strings_peppy.xml").readText()
            Regex("""<string name="peppy_([^"]+)">(.*?)</string>""", RegexOption.DOT_MATCHES_ALL).findAll(xml)
                .associate { match -> match.groupValues[1] to unescapeResource(match.groupValues[2]) }
        }

        fun unescapeResource(value: String): String =
            Regex("""\\(.)""").replace(value.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")) { match ->
                when (val escaped = match.groupValues[1]) {
                    "n" -> "\n"
                    else -> escaped
                }
            }
    }
}
