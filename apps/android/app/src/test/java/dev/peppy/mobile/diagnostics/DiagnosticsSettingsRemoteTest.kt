package dev.peppy.mobile.diagnostics

import android.content.ActivityNotFoundException
import android.content.ClipboardManager
import android.content.Context
import android.content.ContextWrapper
import android.net.Uri
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.R
import dev.peppy.mobile.testing.ComposeTestActivityRule
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class DiagnosticsSettingsRemoteTest {
    private val compose = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(compose)

    private val context: Context get() = ApplicationProvider.getApplicationContext()
    private fun string(id: Int): String = context.getString(id)

    private fun remoteState(
        enabled: Boolean = false,
        bytes: Long = 1024,
        autoShareEnabled: Boolean = false,
    ) = DiagnosticsState(
        enabled = enabled,
        bytes = bytes,
        canSendReport = true,
        ingestHost = HOST,
        canAutoShare = true,
        autoShareEnabled = autoShareEnabled,
    )

    /** Renders the section in a scroll column, as the real page does, so rows and sheet content can scroll into view. */
    private fun setSettings(
        state: DiagnosticsState,
        unlocked: Boolean = true,
        isPlay: Boolean = false,
        appVersion: String = "",
        onAutoShareChanged: suspend (Boolean) -> Unit = {},
        onSendReport: suspend (DiagnosticReportCategory) -> DiagnosticsReportResult? = { null },
        hostContext: Context? = null,
        uriHandler: UriHandler? = null,
    ) {
        compose.setContent {
            CompositionLocalProvider(
                LocalContext provides (hostContext ?: LocalContext.current),
                LocalUriHandler provides (uriHandler ?: LocalUriHandler.current),
            ) {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    DiagnosticsSettingsContent(
                        state = state,
                        onEnabledChanged = {},
                        onShare = {},
                        onClear = {},
                        unlocked = unlocked,
                        isPlay = isPlay,
                        appVersion = appVersion,
                        onAutoShareChanged = onAutoShareChanged,
                        onSendReport = onSendReport,
                    )
                }
            }
        }
    }

    /** A context whose clipboard service is missing, as on a device without a clipboard manager. */
    private fun contextWithoutClipboard(): Context = object : ContextWrapper(context) {
        override fun getSystemService(name: String): Any? =
            if (name == Context.CLIPBOARD_SERVICE) null else super.getSystemService(name)
    }

    /** Opens the report sheet, picks a topic and sends, leaving the sheet open on its outcome. */
    private fun sendReportFromSheet() {
        compose.onNodeWithTag("diagnostics-send-report-row-button").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-topic-sending").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-send").performScrollTo().performClick()
    }

    /** Subtitles are unmerged from their switch row, so read them from the unmerged tree. */
    private fun consentBodyText(): String = textOf("diagnostics-auto-share-consent-body")

    private fun contentDescriptionOf(tag: String): String =
        compose.onNodeWithTag(tag).fetchSemanticsNode()
            .config[SemanticsProperties.ContentDescription].joinToString(separator = ", ")

    private fun textOf(tag: String, useUnmergedTree: Boolean = true): String =
        compose.onNodeWithTag(tag, useUnmergedTree = useUnmergedTree).fetchSemanticsNode()
            .config[SemanticsProperties.Text].joinToString(separator = "") { it.text }

    @Test
    fun communityBuildHidesRemoteControls() {
        setSettings(DiagnosticsState(bytes = 1024))

        compose.onNodeWithTag("diagnostics-verbose-sync-logging").assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-auto-share").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-privacy-remote-text").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-send-report-row").assertDoesNotExist()
    }

    @Test
    fun blankIngestHostHidesRemoteControlsEvenWhenFlagsAreSet() {
        setSettings(DiagnosticsState(bytes = 1024, canSendReport = true, ingestHost = " ", canAutoShare = true))

        compose.onNodeWithTag("diagnostics-auto-share").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-privacy-remote-text").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-send-report-row").assertDoesNotExist()
    }

    @Test
    fun autoShareConsentDoesNotChangeStateUntilConfirmed() {
        val calls = mutableListOf<Boolean>()
        setSettings(remoteState(), onAutoShareChanged = { calls += it })

        compose.onNodeWithTag("diagnostics-auto-share").performClick()
        assertTrue(consentBodyText().contains(HOST))
        assertEquals(emptyList<Boolean>(), calls)

        compose.onNodeWithTag("diagnostics-auto-share-consent-dismiss").performClick()
        compose.onNodeWithTag("diagnostics-auto-share-consent").assertDoesNotExist()
        assertEquals(emptyList<Boolean>(), calls)

        compose.onNodeWithTag("diagnostics-auto-share").performClick()
        compose.onNodeWithTag("diagnostics-auto-share-consent-confirm").performClick()
        assertEquals(listOf(true), calls)
    }

    @Test
    fun activeAutoShareLocksVerboseLoggingAndChangesClearWarning() {
        setSettings(remoteState(enabled = true, autoShareEnabled = true))

        compose.onNodeWithTag("diagnostics-verbose-sync-logging").assertIsNotEnabled()
        assertEquals(string(R.string.peppy_diagnostics_verbose_locked_hint), textOf("diagnostics-verbose-sync-logging-subtitle"))

        compose.onNodeWithTag("diagnostics-clear-logs").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-clear-confirmation", useUnmergedTree = true).assertExists()
        compose.onNodeWithText(string(R.string.peppy_diagnostics_clear_confirm_body_auto_share), useUnmergedTree = true).assertExists()
    }

    @Test
    fun lockedScreenDisablesTurningAutoShareOnWithReasonAndKeepsReportAvailable() {
        setSettings(remoteState(), unlocked = false)

        compose.onNodeWithTag("diagnostics-auto-share").assertIsNotEnabled()
        assertEquals(string(R.string.peppy_diagnostics_auto_share_locked_hint), textOf("diagnostics-auto-share-locked-hint"))
        compose.onNodeWithTag("diagnostics-send-report-row-button").assertIsEnabled()
    }

    @Test
    fun lockedScreenStillAllowsTurningAutoShareOff() {
        val calls = mutableListOf<Boolean>()
        setSettings(
            remoteState(enabled = true, autoShareEnabled = true),
            unlocked = false,
            onAutoShareChanged = { calls += it },
        )

        compose.onNodeWithTag("diagnostics-auto-share").assertIsEnabled().performClick()
        compose.onNodeWithTag("diagnostics-auto-share-consent").assertDoesNotExist()
        assertEquals(listOf(false), calls)
    }

    @Test
    fun emptyLogDisablesSendReportAndShowsHint() {
        setSettings(remoteState(bytes = 0))

        compose.onNodeWithTag("diagnostics-send-report-row-button").performScrollTo().assertIsNotEnabled()
        compose.onNodeWithTag("diagnostics-send-report-empty").performScrollTo().assertIsDisplayed()
    }

    @Test
    fun sendWithoutTopicShowsErrorAndSendsNothing() {
        val sent = mutableListOf<DiagnosticReportCategory>()
        setSettings(remoteState(), onSendReport = {
            sent += it
            null
        })

        compose.onNodeWithTag("diagnostics-send-report-row-button").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-send").performScrollTo().performClick()

        compose.onNodeWithTag("diagnostics-report-topic-error").performScrollTo().assertIsDisplayed()
        assertEquals(emptyList<DiagnosticReportCategory>(), sent)
    }

    @Test
    fun selectedTopicSendsReportShowsReferenceAndCopiesId() {
        val sent = mutableListOf<DiagnosticReportCategory>()
        setSettings(remoteState(), onSendReport = {
            sent += it
            DiagnosticsReportResult("PEPPY-23456789", 3)
        })

        compose.onNodeWithTag("diagnostics-send-report-row-button").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-topic-sending").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-send").performScrollTo().performClick()

        assertEquals(listOf(DiagnosticReportCategory.SENDING), sent)
        compose.onNodeWithTag("diagnostics-report-result").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-report-reference").performScrollTo().assertTextEquals("PEPPY-23456789")

        compose.onNodeWithTag("diagnostics-report-copy").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-report-copy").assertTextEquals(string(R.string.peppy_diagnostics_report_copied))
        val clipboard = context.getSystemService(ClipboardManager::class.java)
        assertEquals("PEPPY-23456789", clipboard.primaryClip?.getItemAt(0)?.text?.toString())
    }

    @Test
    fun githubUrlCarriesPlatformVersionAndReferenceForPlayAndApk() {
        val play = Uri.parse(buildDiagnosticsGithubUrl("PEPPY-23456789", isPlay = true, appVersion = "1.2.3"))
        assertEquals("https", play.scheme)
        assertEquals("github.com", play.host)
        assertEquals("/mattv8/peppy/issues/new", play.path)
        assertEquals("beta-feedback.yml", play.getQueryParameter("template"))
        assertEquals("Android (Google Play)", play.getQueryParameter("platform"))
        assertEquals("1.2.3", play.getQueryParameter("app-version"))
        assertEquals("Diagnostic reference: PEPPY-23456789\n\n", play.getQueryParameter("what-happened"))

        val apk = Uri.parse(buildDiagnosticsGithubUrl("PEPPY-23456789", isPlay = false, appVersion = "1.2.3"))
        assertEquals("Android (GitHub APK)", apk.getQueryParameter("platform"))
    }

    @Test
    fun sendReportWithoutAutoShareCapabilityHidesOnlyAutoShareRow() {
        setSettings(DiagnosticsState(bytes = 1024, canSendReport = true, ingestHost = HOST, canAutoShare = false))

        compose.onNodeWithTag("diagnostics-auto-share").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-send-report-row-button").assertExists()
    }

    @Test
    fun missingBrowserShowsInlineGithubErrorInsteadOfCrashing() {
        val missingBrowser = object : UriHandler {
            override fun openUri(uri: String) {
                throw ActivityNotFoundException()
            }
        }
        setSettings(
            remoteState(),
            uriHandler = missingBrowser,
            onSendReport = { DiagnosticsReportResult("PEPPY-23456789", 3) },
        )
        sendReportFromSheet()

        compose.onNodeWithTag("diagnostics-report-github").performScrollTo()
        assertTrue(contentDescriptionOf("diagnostics-report-github").contains(string(R.string.peppy_about_opens_in_browser)))
        compose.onNodeWithTag("diagnostics-report-github").performClick()

        compose.onNodeWithTag("diagnostics-report-github-error").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-report-result").assertExists()
    }

    @Test
    fun missingClipboardShowsCopyErrorAndDoesNotShowCopied() {
        setSettings(
            remoteState(),
            hostContext = contextWithoutClipboard(),
            onSendReport = { DiagnosticsReportResult("PEPPY-23456789", 3) },
        )
        sendReportFromSheet()

        compose.onNodeWithTag("diagnostics-report-copy").performScrollTo().performClick()

        compose.onNodeWithTag("diagnostics-report-copy-error").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-report-copy").assertTextEquals(string(R.string.peppy_diagnostics_report_copy_id))
    }

    @Test
    fun failedSheetSendShowsOnlySheetErrorAndCancelLeavesNoStaleUploadError() {
        setSettings(
            remoteState().copy(error = DiagnosticsError.UPLOAD),
            onSendReport = { null },
        )
        compose.onNodeWithTag("diagnostics-error").assertExists()

        sendReportFromSheet()

        compose.onNodeWithTag("diagnostics-report-error").assertExists()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()

        compose.onNodeWithTag("diagnostics-report-cancel").performClick()

        compose.onNodeWithTag("diagnostics-report-error").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()
    }

    @Test
    fun cancellingFailedReportDismissesUploadErrorAndRemountShowsNoStaleBanner() {
        // The controller stand-in: the dismissal callback clears the UPLOAD error, as DiagnosticsController.clearUploadError does.
        var state by mutableStateOf(remoteState().copy(error = DiagnosticsError.UPLOAD))
        var mounted by mutableStateOf(true)
        var dismissals = 0
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                if (mounted) {
                    DiagnosticsSettingsContent(
                        state = state,
                        onEnabledChanged = {},
                        onShare = {},
                        onClear = {},
                        onSendReport = { null },
                        onDismissUploadError = {
                            dismissals++
                            state = state.copy(error = null)
                        },
                    )
                }
            }
        }
        compose.onNodeWithTag("diagnostics-error").assertExists()

        sendReportFromSheet()
        compose.onNodeWithTag("diagnostics-report-error").assertExists()
        assertEquals(0, dismissals)

        compose.onNodeWithTag("diagnostics-report-cancel").performClick()

        assertEquals(1, dismissals)
        compose.onNodeWithTag("diagnostics-report-error").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()

        mounted = false
        compose.waitForIdle()
        mounted = true
        compose.waitForIdle()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()
        assertEquals(1, dismissals)
    }

    @Test
    fun unmountingWhileFailedReportSheetIsOpenDismissesUploadError() {
        // The controller stand-in: the dismissal callback clears the UPLOAD error, as DiagnosticsController.clearUploadError does.
        var state by mutableStateOf(remoteState().copy(error = DiagnosticsError.UPLOAD))
        var mounted by mutableStateOf(true)
        var dismissals = 0
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                if (mounted) {
                    DiagnosticsSettingsContent(
                        state = state,
                        onEnabledChanged = {},
                        onShare = {},
                        onClear = {},
                        onSendReport = { null },
                        onDismissUploadError = {
                            dismissals++
                            state = state.copy(error = null)
                        },
                    )
                }
            }
        }
        sendReportFromSheet()
        compose.onNodeWithTag("diagnostics-report-error").assertExists()
        assertEquals(0, dismissals)

        // Navigating away or recreating the page with the failed sheet still open must clear the error.
        mounted = false
        compose.waitForIdle()

        assertEquals(1, dismissals)
        mounted = true
        compose.waitForIdle()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()
    }

    private companion object {
        const val HOST = "ingest.example.test"
    }
}
