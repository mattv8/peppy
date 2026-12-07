package dev.peppy.mobile.pluginrules

import android.content.Context
import android.provider.Settings
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertTextContains
import androidx.core.text.BidiFormatter
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.R
import dev.peppy.mobile.gateway.GatewayAccountDevice
import dev.peppy.mobile.security.DeviceAuthOutcome
import dev.peppy.mobile.security.DeviceAuthenticator
import dev.peppy.mobile.testing.ComposeTestActivityRule
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w480dp-h800dp")
class PluginRulesPagesTest {
    private val compose = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(compose)
    private val context: Context = ApplicationProvider.getApplicationContext()

    private val writerA = "11111111-1111-4111-8111-111111111111"
    private val writerB = "22222222-2222-4222-8222-222222222222"
    private val roster = listOf(
        GatewayAccountDevice(id = writerA, role = "gateway", revoked = false, keyEpoch = 1L, name = "Office Mac"),
        GatewayAccountDevice(id = writerB, role = "gateway", revoked = false, keyEpoch = 1L, name = "Desk"),
    )

    @Test fun masterSwitchIsDisabledUntilTheOverviewLoads() {
        val release = CountDownLatch(1)
        val port = FakePort(overview()).apply { holdReads = release }
        listPage(port)

        compose.onNodeWithTag("plugin-rules-master", useUnmergedTree = true).assertIsNotEnabled()
        release.countDown()
        waitFor("plugin-rules-master")
        compose.waitUntil(5_000) { isEnabled("plugin-rules-master") }
    }

    @Test fun masterSwitchIsDisabledWhileAWriteRunsAndThenShowsTheReadBackValue() {
        val release = CountDownLatch(1)
        val port = FakePort(overview(masterEnabled = false)).apply { holdWrites = release }
        listPage(port)
        waitFor("plugin-rules-master")

        compose.onNodeWithTag("plugin-rules-master").performClick()

        compose.waitUntil(5_000) { !isEnabled("plugin-rules-master") }
        release.countDown()
        compose.waitUntil(5_000) { isEnabled("plugin-rules-master") }
        compose.onNodeWithTag("plugin-rules-master", useUnmergedTree = true).assertIsOn()
        assertEquals(listOf(true), port.masterWrites)
    }

    @Test fun turningOnAsksForDeviceAuthenticationAndStaysOffWhenCancelled() {
        val auth = CountingAuthenticator(DeviceAuthOutcome.CANCELLED)
        val port = FakePort(overview(masterEnabled = false))
        listPage(port, auth)
        waitFor("plugin-rules-master")

        compose.onNodeWithTag("plugin-rules-master").performClick()

        compose.waitUntil(5_000) { auth.calls.get() == 1 && isEnabled("plugin-rules-master") }
        compose.onNodeWithTag("plugin-rules-master", useUnmergedTree = true).assertIsOff()
        assertEquals(emptyList<Boolean>(), port.masterWrites)
        assertFalse(exists("plugin-rules-error"))
    }

    @Test fun turningOffNeedsNoAuthentication() {
        val auth = CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED)
        val port = FakePort(overview(masterEnabled = true))
        listPage(port, auth)
        waitFor("plugin-rules-master")

        compose.onNodeWithTag("plugin-rules-master").performClick()

        compose.waitUntil(5_000) { port.masterWrites.isNotEmpty() }
        assertEquals(0, auth.calls.get())
        assertEquals(listOf(false), port.masterWrites)
    }

    @Test fun lockRequiredRefusesTurningOnWithOnePageError() {
        val port = FakePort(overview(masterEnabled = false))
        listPage(port, CountingAuthenticator(DeviceAuthOutcome.LOCK_REQUIRED))
        waitFor("plugin-rules-master")

        compose.onNodeWithTag("plugin-rules-master").performClick()

        compose.waitUntil(5_000) { exists("plugin-rules-error") }
        compose.onNodeWithTag("plugin-rules-error").assertTextEquals(context.getString(R.string.peppy_plugin_rules_error_lock_required))
        assertEquals(emptyList<Boolean>(), port.masterWrites)
    }

    @Test fun lockRequiredStaysThroughResumeAndClearsWhenThePersonLeaves() {
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(FakePort(overview(entry("Mailer", writerA, enabled = false))), key("Mailer"), owner, CountingAuthenticator(DeviceAuthOutcome.LOCK_REQUIRED))
        waitFor("plugin-rules-entry-switch")
        compose.waitUntil(5_000) { isEnabled("plugin-rules-entry-switch") }

        compose.onNodeWithTag("plugin-rules-entry-switch").performClick()
        compose.waitUntil(5_000) { exists("plugin-rules-entry-error") }
        compose.runOnIdle { owner.pauseAndResume() }
        compose.waitForIdle()
        assertTrue(exists("plugin-rules-entry-error"))

        compose.runOnIdle { owner.send(Lifecycle.Event.ON_PAUSE); owner.send(Lifecycle.Event.ON_STOP) }
        compose.waitUntil(5_000) { !exists("plugin-rules-entry-error") }
    }

    @Test fun loadFailureShowsOneErrorAndRetryWithTheMasterSwitchDisabled() {
        val port = FakePort(null)
        listPage(port)

        compose.waitUntil(5_000) { exists("plugin-rules-retry") }
        compose.onNodeWithTag("plugin-rules-error").assertTextEquals(context.getString(R.string.peppy_plugin_rules_load_failed))
        compose.onNodeWithTag("plugin-rules-master", useUnmergedTree = true).assertIsNotEnabled()
        assertFalse(exists("plugin-rules-list-group"))
    }

    @Test fun listWithNoRuleSetLeftShowsTheEmptyLineAndHint() {
        listPage(FakePort(overview()))

        waitFor("plugin-rules-empty")
        assertTrue(exists("plugin-rules-hint"))
    }

    @Test fun masterInfoButtonOpensThePluginRulesHelp() {
        listPage(FakePort(overview()))
        waitFor("plugin-rules-master-info")

        compose.onNodeWithTag("plugin-rules-master-info", useUnmergedTree = true).performClick()

        compose.waitUntil(5_000) { exists("plugin-rules-master-info-dialog") }
    }

    @Test fun offMasterSubtitleSaysWhatItStops() {
        listPage(FakePort(overview(entry("Mailer", writerA), masterEnabled = false)))

        waitFor("plugin-rules-master")
        assertTrue(textShown("Off. Plugins can't hold, refuse or organize texts."))
    }

    @Test fun twoEntriesOfTheSamePluginShowTheirOwnComputer() {
        val port = FakePort(
            overview(
                entry("Mailer", writerA),
                entry("Mailer", writerB),
            ),
        )
        listPage(port)

        waitFor(entryTag("Mailer", writerA))
        assertTrue(textShown("Set up on Office Mac"))
        assertTrue(textShown("Set up on Desk"))
    }

    @Test fun entryRowsShowNewPowerBadgesAndRuleCount() {
        val port = FakePort(overview(entry("Mailer", writerA, unopened = true, rules = listOf(holdRule(), receiveRule()))))
        listPage(port)

        val tag = entryTag("Mailer", writerA)
        waitFor(tag)
        assertTrue(exists("$tag-new"))
        assertTrue(exists("$tag-hold"))
        assertTrue(exists("$tag-rules"))
        assertFalse(exists("$tag-refuse"))
        assertTrue(textShown("2 rules"))
    }

    @Test fun invalidEntryHasNotUsedBadgeAndNoPowers() {
        val port = FakePort(overview(entry("Broken", writerA, status = PluginRuleEntryStatus.INVALID, rules = emptyList())))
        listPage(port)

        val tag = entryTag("Broken", writerA)
        waitFor(tag)
        assertTrue(exists("$tag-not-used"))
        assertFalse(exists("$tag-hold"))
    }

    @Test fun overLimitRowShowsPowersAndCountButNoNewBadge() {
        val port = FakePort(overview(entry("Extra", writerA, status = PluginRuleEntryStatus.OVER_LIMIT, unopened = true, rules = listOf(holdRule(), receiveRule()))))
        listPage(port)

        val tag = entryTag("Extra", writerA)
        waitFor(tag)
        assertTrue(exists("$tag-not-used"))
        assertTrue(exists("$tag-hold"))
        assertTrue(exists("$tag-rules"))
        assertFalse(exists("$tag-new"))
    }

    @Test fun openingAnEntryMarksItSeenAndTheNewBadgeClearsOnReturn() {
        val port = FakePort(overview(entry("Mailer", writerA, unopened = true)))
        val route = mutableStateOf<PluginRulesRoute>(PluginRulesRoute.Plugins)
        compose.setContent {
            MaterialTheme {
                PluginRulesScreen(route.value, port, roster, CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED)) { route.value = it }
            }
        }
        val tag = entryTag("Mailer", writerA)
        waitFor("$tag-new")

        compose.onNodeWithTag(tag).performClick()
        compose.waitUntil(5_000) { exists("plugin-rules-entry-page-body") }
        compose.waitUntil(5_000) { port.opened.contains(key("Mailer")) }
        compose.onNodeWithTag("plugin-rules-entry-page-back").performClick()

        compose.waitUntil(5_000) { exists(tag) && !exists("$tag-new") }
    }

    @Test fun archiveOnlyEntryIsNeverMarkedOpened() {
        val port = FakePort(overview(entry("Mailer", writerA, rules = listOf(receiveRule()))))
        entryPage(port, key("Mailer"))

        waitFor("plugin-rules-entry-switch")
        compose.waitForIdle()
        assertEquals(emptyList<PluginRuleEntryKey>(), port.opened.toList())
    }

    @Test fun aPoweredUnopenedEntryIsMarkedOpenedOnceAndNotAgainOnRecomposition() {
        val port = FakePort(overview(entry("Mailer", writerA, unopened = true)))
        val revision = mutableStateOf(0)
        compose.setContent {
            MaterialTheme {
                PluginRulesEntryPage(port, key("Mailer"), roster, CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED), onBack = {})
                Text(revision.value.toString(), Modifier.testTag("revision"))
            }
        }
        waitFor("plugin-rules-entry-switch")
        compose.waitUntil(5_000) { port.opened.size == 1 }

        compose.runOnIdle { revision.value++ }
        compose.waitForIdle()
        assertEquals(listOf(key("Mailer")), port.opened.toList())
    }

    @Test fun aRecompositionWithTheSameUnopenedPoweredEntryDoesNotMarkItAgain() {
        val port = FakePort(overview(entry("Mailer", writerA, unopened = true))).apply { marksOpened = false }
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-switch")
        compose.waitUntil(5_000) { port.opened.size == 1 }

        val readsBefore = port.reads.get()
        compose.runOnIdle {
            port.current = overview(entry("Mailer", writerA, unopened = true), entry("Other", writerB))
            owner.pauseAndResume()
        }
        compose.waitUntil(5_000) { port.reads.get() > readsBefore }
        compose.waitForIdle()
        runCatching { compose.waitUntil(1_000) { port.opened.size > 1 } }
        assertEquals(listOf(key("Mailer")), port.opened.toList())
    }

    @Test fun anOverLimitEntryIsNotMarkedOpenedAndIsMarkedOnceWhenItBecomesActive() {
        val port = FakePort(overview(entry("Mailer", writerA, status = PluginRuleEntryStatus.OVER_LIMIT, unopened = true, rules = listOf(holdRule()))))
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-over-limit")
        compose.waitForIdle()
        assertTrue(port.opened.isEmpty())

        compose.runOnIdle {
            port.current = overview(entry("Mailer", writerA, unopened = true, rules = listOf(holdRule())))
            owner.pauseAndResume()
        }
        compose.waitUntil(5_000) { port.opened.size == 1 }
        compose.waitForIdle()
        assertEquals(listOf(key("Mailer")), port.opened.toList())
    }

    @Test fun aPowerGainedWhileOpenIsMarkedOpenedOnce() {
        val port = FakePort(overview(entry("Mailer", writerA, rules = listOf(receiveRule()))))
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-switch")
        compose.waitForIdle()
        assertTrue(port.opened.isEmpty())

        compose.runOnIdle {
            port.current = overview(entry("Mailer", writerA, unopened = true, rules = listOf(holdRule())))
            owner.pauseAndResume()
        }
        compose.waitUntil(5_000) { port.opened.size == 1 }
        compose.waitForIdle()
        assertEquals(listOf(key("Mailer")), port.opened.toList())
    }

    @Test fun entryPageShowsEachRuleSentenceAndItsStatusRows() {
        entryPage(FakePort(overview(entry("Mailer", writerA, rules = listOf(holdRule(), receiveRule())))), key("Mailer"))

        waitFor("plugin-rules-rule-hold-late")
        assertTrue(textShown("Holds the text"))
        assertTrue(descriptionShown("Held texts go out soon after", substring = true))
        compose.onNodeWithTag("plugin-rules-activity-organized").assertTextContains("3", substring = true)
        compose.onNodeWithTag("plugin-rules-activity-held").assertTextContains("2", substring = true)
        assertFalse(exists("plugin-rules-activity-refused"))
        compose.onNodeWithTag("plugin-rules-entry-safety").assertTextContains("one-time codes", substring = true)
        compose.onNodeWithTag("plugin-rules-entry-hint").assertTextContains("Office Mac", substring = true)
    }

    @Test fun ruleInfoNamesTheRuleSoEachOneReadsDistinctly() {
        entryPage(FakePort(overview(entry("Mailer", writerA, rules = listOf(longAddressRule())))), key("Mailer"))

        waitFor("plugin-rules-rule-hold-long-info")
        compose.onNodeWithTag("plugin-rules-rule-hold-long-info", useUnmergedTree = true)
            .assert(hasContentDescription(context.getString(R.string.peppy_help_android_more_about, "Holds the text")))
    }

    @Test fun ruleTextFollowsTheClockSettingOnRecomposition() {
        Settings.System.putString(context.contentResolver, Settings.System.TIME_12_24, "24")
        val clock = mutableStateOf(0)
        compose.setContent {
            MaterialTheme {
                Text(
                    if (clock.value >= 0) rememberPluginRuleText().summary(holdRule(), "Mailer") else "",
                    Modifier.testTag("rule-summary"),
                )
            }
        }
        compose.onNodeWithTag("rule-summary").assertTextContains("22:00", substring = true)

        Settings.System.putString(context.contentResolver, Settings.System.TIME_12_24, "12")
        compose.runOnIdle { clock.value++ }

        compose.onNodeWithTag("rule-summary").assertTextContains("10:00", substring = true)
    }

    @Test fun invalidEntryShowsOnlyTheCalloutAndTheChangeDate() {
        entryPage(FakePort(overview(entry("Broken", writerA, status = PluginRuleEntryStatus.INVALID, rules = emptyList()))), key("Broken"))

        waitFor("plugin-rules-entry-invalid")
        assertTrue(textShown("Office Mac", substring = true))
        assertFalse(exists("plugin-rules-entry-does-group"))
        assertFalse(exists("plugin-rules-entry-reports-group"))
        assertFalse(exists("plugin-rules-activity-held"))
        assertTrue(exists("plugin-rules-activity-changed"))
    }

    @Test fun overLimitEntryShowsItsRulesAndItsOwnCallout() {
        entryPage(
            FakePort(overview(entry("Extra", writerA, status = PluginRuleEntryStatus.OVER_LIMIT, rules = listOf(holdRule(), receiveRule())))),
            key("Extra"),
        )

        waitFor("plugin-rules-entry-over-limit")
        assertTrue(
            textShown(
                "This phone already runs as many plugin rules as it can, so these don't run. To make room, turn off another plugin's rules on the Plugin rules page.",
            ),
        )
        assertTrue(textShown("What these rules do"))
        assertFalse(exists("plugin-rules-entry-invalid"))
        assertTrue(exists("plugin-rules-entry-does-group"))
        assertTrue(exists("plugin-rules-entry-reports-group"))
        assertTrue(exists("plugin-rules-activity-held"))
    }

    @Test fun entryWithdrawnWhileOpenShowsTheGoneLine() {
        val port = FakePort(overview(entry("Mailer", writerA)))
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-switch")

        compose.runOnIdle {
            port.current = overview()
            owner.pauseAndResume()
        }

        compose.waitUntil(5_000) { exists("plugin-rules-entry-gone") }
        assertFalse(exists("plugin-rules-entry-switch-group"))
    }

    @Test fun entryWithdrawnWhileOpenKeepsItsTitle() {
        val port = FakePort(overview(entry("Mailer", writerA)))
        val owner = TestLifecycleOwner().apply { resume() }
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-switch")

        compose.runOnIdle {
            port.current = overview()
            owner.pauseAndResume()
        }

        compose.waitUntil(5_000) { exists("plugin-rules-entry-gone") }
        compose.onNodeWithTag("plugin-rules-entry-page-title").assertTextContains("Mailer", substring = true)
        assertFalse(textShown(context.getString(R.string.peppy_plugin_rules_title)))
    }

    @Test fun entrySwitchIsDisabledBeforeLoadAndDuringAWrite() {
        val release = CountDownLatch(1)
        val port = FakePort(overview(entry("Mailer", writerA))).apply { holdWrites = release }
        entryPage(port, key("Mailer"))
        waitFor("plugin-rules-entry-switch")

        compose.onNodeWithTag("plugin-rules-entry-switch").performClick()

        compose.waitUntil(5_000) { !isEnabled("plugin-rules-entry-switch") }
        release.countDown()
        compose.waitUntil(5_000) { isEnabled("plugin-rules-entry-switch") }
        compose.onNodeWithTag("plugin-rules-entry-switch-subtitle", useUnmergedTree = true).assertTextContains("Office Mac", substring = true)
        assertEquals(listOf(key("Mailer") to false), port.entryWrites)
    }

    @Test fun aSecondTapWhileAWriteIsBusyWritesNothing() {
        val release = CountDownLatch(1)
        val port = FakePort(overview(entry("Mailer", writerA))).apply { holdWrites = release }
        entryPage(port, key("Mailer"))
        waitFor("plugin-rules-entry-switch")

        compose.onNodeWithTag("plugin-rules-entry-switch").performClick()
        compose.onNodeWithTag("plugin-rules-entry-switch").performTouchInput { click() }
        release.countDown()
        compose.waitUntil(5_000) { isEnabled("plugin-rules-entry-switch") }
        compose.waitForIdle()

        assertEquals(listOf(key("Mailer") to false), port.entryWrites)
    }

    @Test fun aReadThatStartedBeforeAWriteDoesNotOverwriteItsReadBack() {
        val owner = TestLifecycleOwner().apply { resume() }
        val port = FakePort(overview(entry("Mailer", writerA, enabled = false)))
        entryPageWithLifecycle(port, key("Mailer"), owner)
        waitFor("plugin-rules-entry-switch")
        compose.waitUntil(5_000) { isEnabled("plugin-rules-entry-switch") }

        val release = CountDownLatch(1)
        port.holdReads = release
        val readsBefore = port.reads.get()
        compose.runOnIdle { owner.pauseAndResume() }
        compose.waitUntil(5_000) { port.pendingReads.get() == 1 }

        compose.onNodeWithTag("plugin-rules-entry-switch").performClick()
        compose.waitUntil(5_000) { port.entryWrites.isNotEmpty() && isEnabled("plugin-rules-entry-switch") }
        compose.onNodeWithTag("plugin-rules-entry-switch", useUnmergedTree = true).assertIsOn()

        release.countDown()
        compose.waitUntil(5_000) { port.reads.get() > readsBefore }
        compose.waitForIdle()
        compose.onNodeWithTag("plugin-rules-entry-switch", useUnmergedTree = true).assertIsOn()
    }

    @Test fun offMasterShowsTheEntryLineAndKeepsTheRulesVisible() {
        entryPage(FakePort(overview(entry("Mailer", writerA), masterEnabled = false)), key("Mailer"))

        waitFor("plugin-rules-entry-master-off")
        waitFor("plugin-rules-rule-hold-late")
    }

    @Test fun offEntryWithAHoldRuleShowsTheHeldTextNote() {
        entryPage(FakePort(overview(entry("Mailer", writerA, enabled = false))), key("Mailer"))

        waitFor("plugin-rules-entry-off-note")
        compose.onNodeWithTag("plugin-rules-entry-off-note").assertTextEquals("Off. Texts aren't held, and any that were go out at the next sync.")
    }

    @Test fun masterOffAndEntryOffShowOnlyTheMasterLine() {
        entryPage(FakePort(overview(entry("Mailer", writerA, enabled = false), masterEnabled = false)), key("Mailer"))

        waitFor("plugin-rules-entry-master-off")
        assertFalse(exists("plugin-rules-entry-off-note"))
    }

    @Test fun rightToLeftNameIsBidiIsolatedInTheEntryTitle() {
        val name = "שלום"
        entryPage(FakePort(overview(entry("hebrew", writerA, name = name))), key("hebrew"))

        waitFor("plugin-rules-entry-page-title")
        val isolated = BidiFormatter.getInstance().unicodeWrap(name)
        assertTrue(isolated != name)
        compose.onNodeWithTag("plugin-rules-entry-page-title").assertTextEquals(isolated)
    }

    @Test fun pluginNameRendersLiterallyOnTheEntryPage() {
        val name = "Tricky %1\$s <b>x</b>"
        entryPage(FakePort(overview(entry("tricky", writerA, name = name))), key("tricky"))

        waitFor("plugin-rules-entry-page-title")
        compose.onNodeWithTag("plugin-rules-entry-page-title").assertTextContains(name, substring = true)
    }

    @Test fun accountRowIsHiddenWithoutEntries() {
        val port = FakePort(overview())
        accountRow(port)

        compose.waitUntil(5_000) { port.reads.get() > 0 }
        compose.waitForIdle()
        assertFalse(exists("account-plugin-rules-row"))
    }

    @Test fun accountRowShowsCountAndNewUntilAnEntryIsOpened() {
        val port = FakePort(overview(entry("A", writerA, unopened = true), entry("B", writerB)))
        accountRow(port)

        waitFor("account-plugin-rules-row")
        assertTrue(textShown("2 plugins"))
        assertTrue(exists("account-plugin-rules-row-attention"))
    }

    @Test fun accountRowIgnoresNewOnAnOverLimitEntry() {
        accountRow(FakePort(overview(entry("Extra", writerA, status = PluginRuleEntryStatus.OVER_LIMIT, unopened = true, rules = listOf(holdRule())))))

        waitFor("account-plugin-rules-row")
        assertFalse(exists("account-plugin-rules-row-attention"))
    }

    @Test fun accountRowShowsOffWhenTheMasterSwitchIsOff() {
        accountRow(FakePort(overview(entry("A", writerA), masterEnabled = false)))

        waitFor("account-plugin-rules-row")
        assertTrue(textShown(context.getString(R.string.peppy_settings_off)))
        assertFalse(exists("account-plugin-rules-row-attention"))
    }

    @Test fun failedReadHidesTheAccountRow() {
        val port = FakePort(null)
        accountRow(port)

        compose.waitUntil(5_000) { port.reads.get() > 0 }
        compose.waitForIdle()
        assertFalse(exists("account-plugin-rules-row"))
    }

    private fun listPage(port: PluginRulesPort, auth: DeviceAuthenticator = CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED)) {
        compose.setContent {
            MaterialTheme {
                PluginRulesListPage(port, roster, auth, onBack = {}, onOpenEntry = {})
            }
        }
    }

    private fun entryPage(port: PluginRulesPort, entryKey: PluginRuleEntryKey) {
        compose.setContent {
            MaterialTheme {
                PluginRulesEntryPage(port, entryKey, roster, CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED), onBack = {})
            }
        }
    }

    private fun entryPageWithLifecycle(
        port: PluginRulesPort,
        entryKey: PluginRuleEntryKey,
        owner: TestLifecycleOwner,
        auth: DeviceAuthenticator = CountingAuthenticator(DeviceAuthOutcome.AUTHENTICATED),
    ) {
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides owner) {
                MaterialTheme {
                    PluginRulesEntryPage(port, entryKey, roster, auth, onBack = {})
                }
            }
        }
    }

    private fun accountRow(port: PluginRulesPort) {
        compose.setContent { MaterialTheme { PluginRulesAccountRow(port, onOpen = {}) } }
    }

    private fun exists(tag: String) = compose.onAllNodesWithTag(tag, useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()

    private fun waitFor(tag: String) = compose.waitUntil(5_000) { exists(tag) }

    private fun textShown(text: String, substring: Boolean = false) =
        compose.onAllNodesWithText(text, substring = substring, useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()

    private fun descriptionShown(text: String, substring: Boolean = false) =
        runCatching {
            compose.onNode(hasContentDescription(text, substring = substring), useUnmergedTree = true).fetchSemanticsNode()
        }.isSuccess

    private fun isEnabled(tag: String): Boolean =
        compose.onAllNodesWithTag(tag, useUnmergedTree = true).fetchSemanticsNodes().firstOrNull()
            ?.config?.contains(SemanticsProperties.Disabled) == false

    private fun entryTag(plugin: String, writer: String) = pluginRuleEntryTag(key(plugin, writer))

    private fun key(plugin: String, writer: String = writerA) = PluginRuleEntryKey("plugin-$plugin", writer)

    private fun entry(
        plugin: String,
        writer: String = writerA,
        name: String = plugin,
        status: PluginRuleEntryStatus = PluginRuleEntryStatus.ACTIVE,
        enabled: Boolean = true,
        rules: List<PluginRule> = listOf(holdRule()),
        unopened: Boolean = false,
    ) = PluginRuleEntry(
        key = key(plugin, writer),
        pluginName = name,
        enabled = enabled,
        status = status,
        rules = rules,
        organized7d = 3L,
        held7d = 2L,
        refused7d = 0L,
        changedAtMs = 1_700_000_000_000L,
        unopenedSendPower = unopened,
    )

    private fun holdRule() = PluginRule(
        id = "hold-late",
        trigger = PluginRuleTrigger.SEND_DISPATCH,
        actions = setOf(PluginRuleAction.HOLD_SEND),
        addresses = listOf("+1 555 0100"),
        phrases = emptyList(),
        window = PluginRuleWindow(startMinute = 1320, endMinute = 60, weekdays = emptySet()),
        transports = emptySet(),
    )

    private fun longAddressRule() = PluginRule(
        id = "hold-long",
        trigger = PluginRuleTrigger.SEND_DISPATCH,
        actions = setOf(PluginRuleAction.HOLD_SEND),
        addresses = listOf("+1 555 0100", "x".repeat(40)),
        phrases = emptyList(),
        window = null,
        transports = emptySet(),
    )

    private fun receiveRule() = PluginRule(
        id = "archive-promo",
        trigger = PluginRuleTrigger.MESSAGE_RECEIVED,
        actions = setOf(PluginRuleAction.ARCHIVE),
        addresses = emptyList(),
        phrases = listOf("promo"),
        window = null,
        transports = emptySet(),
    )

    private fun overview(vararg entries: PluginRuleEntry, masterEnabled: Boolean = true) =
        PluginRulesOverview(masterEnabled = masterEnabled, entries = entries.toList())

    private class CountingAuthenticator(private val outcome: DeviceAuthOutcome) : DeviceAuthenticator {
        val calls = AtomicInteger()

        override suspend fun authenticate(): DeviceAuthOutcome {
            calls.incrementAndGet()
            return outcome
        }
    }

    /** Drives the page's lifecycle by hand, so a test can start and stop the resume refresh and the ON_STOP clear. */
    private class TestLifecycleOwner : LifecycleOwner {
        private val registry = LifecycleRegistry.createUnsafe(this)

        override val lifecycle: Lifecycle get() = registry

        fun resume() {
            send(Lifecycle.Event.ON_CREATE)
            send(Lifecycle.Event.ON_START)
            send(Lifecycle.Event.ON_RESUME)
        }

        fun pauseAndResume() {
            send(Lifecycle.Event.ON_PAUSE)
            send(Lifecycle.Event.ON_RESUME)
        }

        fun send(event: Lifecycle.Event) = registry.handleLifecycleEvent(event)
    }

    private class FakePort(initial: PluginRulesOverview?) : PluginRulesPort {
        @Volatile var current: PluginRulesOverview? = initial
        @Volatile var holdReads: CountDownLatch? = null
        @Volatile var holdWrites: CountDownLatch? = null
        @Volatile var marksOpened = true
        val reads = AtomicInteger()
        val pendingReads = AtomicInteger()
        val opened = CopyOnWriteArrayList<PluginRuleEntryKey>()
        val masterWrites = CopyOnWriteArrayList<Boolean>()
        val entryWrites = CopyOnWriteArrayList<Pair<PluginRuleEntryKey, Boolean>>()

        override fun overview(nowMs: Long): PluginRulesOverview? {
            val snapshot = current
            pendingReads.incrementAndGet()
            holdReads?.await()
            pendingReads.decrementAndGet()
            reads.incrementAndGet()
            return snapshot
        }

        override fun setMasterEnabled(enabled: Boolean, nowMs: Long): PluginRulesOverview? {
            holdWrites?.await()
            masterWrites += enabled
            current = current?.copy(masterEnabled = enabled)
            return current
        }

        override fun setEntryEnabled(key: PluginRuleEntryKey, enabled: Boolean, nowMs: Long): PluginRulesOverview? {
            holdWrites?.await()
            entryWrites += key to enabled
            current = current?.let { overview ->
                overview.copy(entries = overview.entries.map { if (it.key == key) it.copy(enabled = enabled) else it })
            }
            return current
        }

        override fun markEntryOpened(key: PluginRuleEntryKey) {
            opened += key
            if (!marksOpened) return
            current = current?.let { overview ->
                overview.copy(entries = overview.entries.map { if (it.key == key) it.copy(unopenedSendPower = false) else it })
            }
        }
    }
}
