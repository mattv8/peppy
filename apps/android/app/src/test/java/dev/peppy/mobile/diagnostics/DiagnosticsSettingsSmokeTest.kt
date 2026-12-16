package dev.peppy.mobile.diagnostics

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import dev.peppy.mobile.testing.ComposeTestActivityRule
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class DiagnosticsSettingsSmokeTest {
    private val compose = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(compose)

    @Test
    fun retainedLogsRemainActionableWithoutRecordingToggle() {
        var state by mutableStateOf(DiagnosticsState(bytes = 1024, dropped = 2))

        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) { DiagnosticsSettingsContent(
                state = state,
                onSave = {},
                onClear = { state = state.copy(bytes = 0) },
            ) }
        }

        compose.onNodeWithTag("diagnostics-verbose-sync-logging").assertDoesNotExist()
        compose.onNodeWithTag("diagnostics-save-log").assertIsEnabled()
        compose.onNodeWithTag("diagnostics-clear-logs").assertIsEnabled()
    }

    @Test
    fun failedSaveShowsOneNoticeNotTheControllerExportError() {
        compose.setContent {
            DiagnosticsSettingsContent(
                state = DiagnosticsState(bytes = 1024, error = DiagnosticsError.EXPORT),
                saveStatus = false,
                onSave = {},
                onClear = {},
            )
        }

        compose.onNodeWithTag("diagnostics-save-status").assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-error").assertDoesNotExist()
    }

    @Test
    fun busyStateDisablesControlsAndShowsTheControllerError() {
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) { DiagnosticsSettingsContent(
                state = DiagnosticsState(bytes = 1024, busy = true, error = DiagnosticsError.EXPORT),
                onSave = {},
                onClear = {},
            ) }
        }

        compose.onNodeWithTag("diagnostics-save-log").assertIsNotEnabled()
        compose.onNodeWithTag("diagnostics-clear-logs").assertIsNotEnabled()
        compose.onNodeWithTag("diagnostics-busy").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("diagnostics-error").performScrollTo().assertIsDisplayed()
    }

    @Test
    fun clearRequiresConfirmationAndCancelLeavesRetainedLogs() {
        var state by mutableStateOf(DiagnosticsState(bytes = 1024))
        var clearCalls = 0

        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) { DiagnosticsSettingsContent(
                state = state,
                onSave = {},
                onClear = { clearCalls += 1; state = state.copy(bytes = 0) },
            ) }
        }

        compose.onNodeWithTag("diagnostics-clear-logs").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-clear-cancel").performClick()
        compose.onNodeWithTag("diagnostics-clear-confirmation").assertDoesNotExist()
        assertEquals(0, clearCalls)
        compose.onNodeWithTag("diagnostics-clear-logs").performScrollTo().performClick()
        compose.onNodeWithTag("diagnostics-clear-confirm").performClick()
        assertEquals(1, clearCalls)
    }
}
