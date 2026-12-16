package dev.peppy.mobile.diagnostics

import android.content.ClipData
import android.content.ClipboardManager
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.focusable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.peppy.mobile.R
import dev.peppy.mobile.approval.actions
import dev.peppy.mobile.ui.ActionRow
import dev.peppy.mobile.ui.ConsentSheet
import dev.peppy.mobile.ui.DetailsStatusRow
import dev.peppy.mobile.ui.InfoButton
import dev.peppy.mobile.ui.SettingToggleRow
import dev.peppy.mobile.ui.SettingsGroup
import java.io.InputStream
import java.io.OutputStream
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal data class DiagnosticsActions(
    val canSave: Boolean,
    val canClear: Boolean,
)

internal fun diagnosticsActions(state: DiagnosticsState) = DiagnosticsActions(
    canSave = state.bytes > 0 && !state.busy,
    canClear = state.bytes > 0 && !state.busy,
)

private fun diagnosticsTime(epochMs: Long): String =
    DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(epochMs))

internal fun diagnosticsSize(bytes: Long): String = when {
    bytes < 1024 -> "$bytes B"
    bytes < 1024 * 1024 -> "${bytes / 1024} KiB"
    else -> String.format(java.util.Locale.US, "%.1f MiB", bytes / (1024.0 * 1024.0))
}

internal suspend fun copyDiagnosticsSnapshot(
    openInput: () -> InputStream?,
    openOutput: () -> OutputStream?,
    isCurrent: () -> Boolean,
    cleanup: () -> Unit,
): Boolean {
    var complete = false
    try {
        if (!isCurrent()) return false
        val input = openInput() ?: return false
        input.use { source ->
            val output = openOutput() ?: return false
            output.use { destination ->
                val buffer = ByteArray(8192)
                while (true) {
                    currentCoroutineContext().ensureActive()
                    if (!isCurrent()) return false
                    val count = source.read(buffer)
                    if (count < 0) break
                    destination.write(buffer, 0, count)
                }
            }
        }
        currentCoroutineContext().ensureActive()
        complete = isCurrent()
        return complete
    } catch (error: CancellationException) {
        throw error
    } catch (_: Exception) {
        return false
    } finally {
        if (!complete) runCatching { cleanup() }
    }
}

private const val REPORT_COPIED_MS = 2_000L
private const val LARGE_FONT_SCALE = 1.15f

internal fun diagnosticsFeedbackUrl(reportId: String?): String =
    if (reportId != null && Regex("^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$").matches(reportId)) {
        "https://peppy.pro/feedback#report=$reportId"
    } else {
        "https://peppy.pro/feedback"
    }

private fun DiagnosticReportCategory.labelRes(): Int = when (this) {
    DiagnosticReportCategory.SENDING -> R.string.peppy_diagnostics_category_sending
    DiagnosticReportCategory.RECEIVING -> R.string.peppy_diagnostics_category_receiving
    DiagnosticReportCategory.RCS_LINK -> R.string.peppy_diagnostics_category_rcs_link
    DiagnosticReportCategory.TYPING -> R.string.peppy_diagnostics_category_typing
    DiagnosticReportCategory.CONTACTS -> R.string.peppy_diagnostics_category_contacts
    DiagnosticReportCategory.NOTIFICATIONS -> R.string.peppy_diagnostics_category_notifications
    DiagnosticReportCategory.SYNC_PERFORMANCE -> R.string.peppy_diagnostics_category_sync_performance
    DiagnosticReportCategory.OTHER -> R.string.peppy_diagnostics_category_other
}

/**
 * Diagnostics section. [unlocked] is false on the locked screen: Auto-share can still be turned off there, but not on.
 */
@Composable
internal fun DiagnosticsSettings(unlocked: Boolean = true) {
    val state by DiagnosticsController.state.collectAsState()
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var saveStatus by remember { mutableStateOf<Boolean?>(null) }
    var saving by remember { mutableStateOf(false) }
    var choosingDestination by rememberSaveable { mutableStateOf(false) }
    var pendingExport by rememberSaveable { mutableStateOf<Uri?>(null) }
    val saveLauncher = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("text/plain")) { destination ->
        choosingDestination = false
        val source = pendingExport
        pendingExport = null
        if (destination != null) {
            saving = true
            saveStatus = null
            scope.launch {
                try {
                    saveStatus = withContext(Dispatchers.IO) {
                        val resolver = context.contentResolver
                        if (source == null) {
                            runCatching { resolver.delete(destination, null, null) }
                            false
                        } else {
                            copyDiagnosticsSnapshot(
                                openInput = { resolver.openInputStream(source) },
                                openOutput = { resolver.openOutputStream(destination, "wt") },
                                isCurrent = { DiagnosticsController.isExportCurrent(source) },
                                cleanup = {
                                    try {
                                        if (resolver.delete(destination, null, null) == 0) {
                                            resolver.openOutputStream(destination, "wt")?.close()
                                        }
                                    } catch (_: Exception) {
                                        runCatching { resolver.openOutputStream(destination, "wt")?.close() }
                                    }
                                },
                            )
                        }
                    }
                } finally {
                    saving = false
                }
            }
        }
    }

    DiagnosticsSettingsContent(
        state = state.copy(busy = state.busy || saving || choosingDestination),
        onSave = {
            saving = true
            saveStatus = null
            scope.launch {
                try {
                    val source = withContext(Dispatchers.IO) { DiagnosticsController.export() }
                    if (source != null && DiagnosticsController.isExportCurrent(source)) {
                        pendingExport = source
                        try {
                            choosingDestination = true
                            saveLauncher.launch("peppy-diagnostics.txt")
                        } catch (_: RuntimeException) {
                            choosingDestination = false
                            pendingExport = null
                            saveStatus = false
                        }
                    } else {
                        saveStatus = false
                    }
                } finally {
                    saving = false
                }
            }
        },
        saveStatus = saveStatus,
        onClear = {
            scope.launch {
                withContext(Dispatchers.IO) { DiagnosticsController.clear() }
            }
        },
        unlocked = unlocked,
        onAutoShareChanged = { enabled -> DiagnosticsController.setAutoShare(context, enabled) },
        onSendReport = { category -> DiagnosticsController.sendReport(category) },
        onDismissUploadError = { DiagnosticsController.clearUploadError() },
    )
}

@OptIn(ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
internal fun DiagnosticsSettingsContent(
    state: DiagnosticsState,
    onSave: () -> Unit,
    onClear: () -> Unit,
    unlocked: Boolean = true,
    saveStatus: Boolean? = null,
    onAutoShareChanged: suspend (Boolean) -> Unit = {},
    onSendReport: suspend (DiagnosticReportCategory) -> DiagnosticsReportResult? = { null },
    onDismissUploadError: () -> Unit = {},
) {
    val actions = diagnosticsActions(state)
    val scope = rememberCoroutineScope()
    // Read outside the report sheet: a dialog window does not inherit the page's context, so the sheet must not look it up.
    val clipboard = LocalContext.current.getSystemService(ClipboardManager::class.java)
    var clearConfirmationVisible by remember { mutableStateOf(false) }
    var consentVisible by remember { mutableStateOf(false) }
    var reportSheetVisible by remember { mutableStateOf(false) }
    var reportSending by remember { mutableStateOf(false) }
    var reportUploadError by remember { mutableStateOf(false) }
    // The report sheet shows its own upload failure, so the group behind it must not repeat the UPLOAD error.
    var sheetOwnsUploadError by remember { mutableStateOf(false) }
    var reportResult by remember { mutableStateOf<DiagnosticsReportResult?>(null) }
    var selectedCategory by remember { mutableStateOf<DiagnosticReportCategory?>(null) }
    var topicRequiredError by remember { mutableStateOf(false) }
    val workingLabel = stringResource(R.string.peppy_diagnostics_working)
    val ingestHost = state.ingestHost?.takeIf { it.isNotBlank() }
    val showRemoteReport = state.canSendReport && ingestHost != null
    val showAutoShare = state.canSendReport && state.canAutoShare && ingestHost != null
    val autoShareLockedOff = !unlocked && !state.autoShareEnabled
    // A failed save shows its own notice, so the group does not repeat the EXPORT error beside it.
    val groupError = state.error?.takeUnless {
        (it == DiagnosticsError.UPLOAD && sheetOwnsUploadError) || (it == DiagnosticsError.EXPORT && saveStatus == false)
    }
    val title = stringResource(R.string.peppy_diagnostics_title)
    val expiresAtMs = state.autoShareExpiresAtMs
    val sharingStatus = when {
        state.autoShareEnabled && expiresAtMs != null -> stringResource(R.string.peppy_diagnostics_sharing_until, diagnosticsTime(expiresAtMs))
        state.autoShareEnabled -> stringResource(R.string.peppy_diagnostics_sharing_on)
        else -> stringResource(R.string.peppy_diagnostics_sharing_off)
    }
    val infoBody = listOfNotNull(
        stringResource(R.string.peppy_diagnostics_privacy),
        stringResource(R.string.peppy_diagnostics_about_report),
        stringResource(R.string.peppy_diagnostics_about_log),
        ingestHost?.let { stringResource(R.string.peppy_diagnostics_privacy_remote, it) }
            ?: stringResource(R.string.peppy_diagnostics_no_upload),
        sharingStatus.takeIf { showAutoShare },
    ).joinToString("\n\n")
    val uriHandler = LocalUriHandler.current
    var feedbackOpenFailed by remember { mutableStateOf(false) }

    LaunchedEffect(unlocked) { if (!unlocked) consentVisible = false }
    LaunchedEffect(state.error) {
        if (state.error != null && state.error != DiagnosticsError.UPLOAD) sheetOwnsUploadError = false
    }
    // Leaving the page or recreating the activity with the failed sheet open must not leave UPLOAD to reappear later.
    // Keyed on Unit so it runs only when the content leaves composition, never when the sheet opens or closes.
    DisposableEffect(Unit) {
        onDispose { if (reportSheetVisible) onDismissUploadError() }
    }

    fun closeReportSheet() {
        reportSheetVisible = false
        reportResult = null
        selectedCategory = null
        topicRequiredError = false
        reportUploadError = false
        onDismissUploadError()
    }

    fun sendSelectedReport() {
        val category = selectedCategory
        if (category == null) {
            topicRequiredError = true
            return
        }
        reportUploadError = false
        reportSending = true
        scope.launch {
            val result = try {
                onSendReport(category)
            } finally {
                reportSending = false
            }
            if (result == null) {
                reportUploadError = true
                sheetOwnsUploadError = true
            } else {
                sheetOwnsUploadError = false
                reportResult = result
                selectedCategory = null
            }
        }
    }

    SettingsGroup("diagnostics-section", title) {
        InfoButton(
            topic = title,
            title = stringResource(R.string.peppy_diagnostics_about),
            body = infoBody,
            tag = "info-diagnostics-section",
        )
        Text(
            stringResource(R.string.peppy_diagnostics_report_problem),
            Modifier.padding(top = 8.dp).semantics { heading() },
            style = MaterialTheme.typography.titleSmall,
        )
        if (showRemoteReport) {
            ActionRow(
                tag = "diagnostics-send-report-row",
                label = stringResource(R.string.peppy_diagnostics_send_report_title),
                actionLabel = stringResource(R.string.peppy_diagnostics_send_report),
                onAction = { reportSheetVisible = true },
                enabled = state.bytes > 0 && !state.busy,
            )
            if (state.bytes == 0L) {
                Text(
                    stringResource(R.string.peppy_diagnostics_send_report_empty),
                    Modifier.testTag("diagnostics-send-report-empty"),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
        val feedbackWithoutLogsLabel = stringResource(R.string.peppy_diagnostics_feedback_without_logs)
        val opensInBrowser = stringResource(R.string.peppy_about_opens_in_browser)
        TextButton(
            onClick = { feedbackOpenFailed = !openUriSafely(uriHandler, diagnosticsFeedbackUrl(null)) },
            modifier = Modifier
                .semantics { contentDescription = "$feedbackWithoutLogsLabel, $opensInBrowser" }
                .testTag("diagnostics-feedback-without-logs"),
        ) {
            Text(feedbackWithoutLogsLabel)
            Spacer(Modifier.width(8.dp))
            Icon(Icons.AutoMirrored.Filled.OpenInNew, contentDescription = null, modifier = Modifier.size(18.dp))
        }
        Text(
            stringResource(R.string.peppy_diagnostics_feedback_eligibility),
            Modifier.testTag("diagnostics-feedback-eligibility"),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (feedbackOpenFailed) {
            Text(
                stringResource(R.string.peppy_diagnostics_report_feedback_open_failed),
                Modifier.testTag("diagnostics-feedback-error").semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
            )
        }
        if (showAutoShare) {
            // SettingToggleRow exposes no modifier for its subtitle, so the polite live region wraps the whole row.
            Box(Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite }) {
                SettingToggleRow(
                    title = stringResource(R.string.peppy_diagnostics_auto_share),
                    tag = "diagnostics-auto-share",
                    checked = state.autoShareEnabled,
                    enabled = !state.busy && (unlocked || state.autoShareEnabled),
                    onCheckedChange = { wantOn ->
                        when {
                            !wantOn -> scope.launch { onAutoShareChanged(false) }
                            unlocked && !state.busy -> consentVisible = true
                        }
                    },
                    subtitle = when {
                        autoShareLockedOff -> stringResource(R.string.peppy_diagnostics_auto_share_locked_hint)
                        state.autoShareEnabled && expiresAtMs != null -> stringResource(
                            R.string.peppy_diagnostics_auto_share_active_until,
                            diagnosticsTime(expiresAtMs),
                        )
                        state.autoShareEnabled -> stringResource(R.string.peppy_diagnostics_auto_share_on)
                        else -> stringResource(R.string.peppy_diagnostics_auto_share_off)
                    },
                    subtitleTag = if (autoShareLockedOff) "diagnostics-auto-share-locked-hint" else "diagnostics-auto-share-subtitle",
                )
            }
        }
        Text(
            stringResource(R.string.peppy_diagnostics_local_log),
            Modifier.padding(top = 16.dp).semantics { heading() },
            style = MaterialTheme.typography.titleSmall,
        )
        val oldest = state.oldestEventAtMs
        val newest = state.newestEventAtMs
        if (oldest != null && newest != null) {
            Text(
                stringResource(R.string.peppy_diagnostics_log_coverage, diagnosticsTime(oldest), diagnosticsTime(newest)),
                Modifier.testTag("diagnostics-log-coverage"),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        DetailsStatusRow(
            "diagnostics-retained-size",
            stringResource(R.string.peppy_diagnostics_retained_size),
            stringResource(R.string.peppy_diagnostics_retained_of_limit, diagnosticsSize(state.bytes)),
        )
        DetailsStatusRow(
            "diagnostics-dropped-events",
            stringResource(R.string.peppy_diagnostics_dropped_events),
            state.dropped.toString(),
        )
        when (saveStatus) {
            true -> Text(
                stringResource(R.string.peppy_diagnostics_log_saved),
                Modifier.testTag("diagnostics-save-status").semantics { liveRegion = LiveRegionMode.Polite },
                color = MaterialTheme.colorScheme.onSurface,
            )
            false -> Text(
                stringResource(R.string.peppy_diagnostics_error_save),
                Modifier.testTag("diagnostics-save-status").semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
            )
            null -> Unit
        }
        groupError?.let { error ->
            Text(
                stringResource(
                    when (error) {
                        DiagnosticsError.STORAGE -> R.string.peppy_diagnostics_error_storage
                        DiagnosticsError.EXPORT -> R.string.peppy_diagnostics_error_save
                        DiagnosticsError.CLEAR -> R.string.peppy_diagnostics_error_clear
                        DiagnosticsError.UPLOAD -> R.string.peppy_diagnostics_error_upload
                        DiagnosticsError.AUTO_SHARE -> R.string.peppy_diagnostics_error_auto_share
                    },
                ),
                Modifier
                    .padding(vertical = 8.dp)
                    .testTag("diagnostics-error")
                    .semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        FlowRow(
            Modifier.padding(top = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = onSave,
                enabled = actions.canSave,
                modifier = Modifier.testTag("diagnostics-save-log"),
            ) { Text(stringResource(R.string.peppy_diagnostics_save_log)) }
            OutlinedButton(
                onClick = { clearConfirmationVisible = true },
                enabled = actions.canClear,
                modifier = Modifier.testTag("diagnostics-clear-logs"),
            ) { Text(stringResource(R.string.peppy_diagnostics_clear_logs)) }
            if (state.busy) {
                Box(Modifier.heightIn(min = 40.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(
                        Modifier
                            .size(24.dp)
                            .testTag("diagnostics-busy")
                            .semantics {
                                contentDescription = workingLabel
                                liveRegion = LiveRegionMode.Polite
                            },
                        strokeWidth = 2.dp,
                    )
                }
            }
        }
    }

    if (clearConfirmationVisible) {
        AlertDialog(
            onDismissRequest = { clearConfirmationVisible = false },
            title = { Text(stringResource(R.string.peppy_diagnostics_clear_confirm_title)) },
            text = {
                Text(
                    stringResource(
                        if (state.autoShareEnabled) {
                            R.string.peppy_diagnostics_clear_confirm_body_auto_share
                        } else {
                            R.string.peppy_diagnostics_clear_confirm_body
                        },
                    ),
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        clearConfirmationVisible = false
                        onClear()
                    },
                    modifier = Modifier.testTag("diagnostics-clear-confirm"),
                    colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error),
                ) { Text(stringResource(R.string.peppy_diagnostics_clear_confirm)) }
            },
            dismissButton = {
                TextButton(
                    onClick = { clearConfirmationVisible = false },
                    modifier = Modifier.testTag("diagnostics-clear-cancel"),
                ) { Text(stringResource(R.string.peppy_cancel)) }
            },
            modifier = Modifier.testTag("diagnostics-clear-confirmation"),
        )
    }

    if (consentVisible && showAutoShare) {
        ConsentSheet(
            tag = "diagnostics-auto-share-consent",
            title = stringResource(R.string.peppy_diagnostics_auto_share_consent_title),
            body = stringResource(R.string.peppy_diagnostics_auto_share_consent_body, ingestHost) + "\n\n" +
                stringResource(R.string.peppy_diagnostics_auto_share_consent_cost) + "\n\n" +
                stringResource(R.string.peppy_diagnostics_auto_share_consent_stop),
            confirmLabel = stringResource(R.string.peppy_diagnostics_auto_share_enable),
            dismissLabel = stringResource(R.string.peppy_cancel),
            showPrivacyPolicy = true,
            onDismiss = { consentVisible = false },
            onConfirm = {
                consentVisible = false
                scope.launch { onAutoShareChanged(true) }
            },
        )
    }

    if (reportSheetVisible && showRemoteReport) {
        val sheetState = rememberModalBottomSheetState(
            skipPartiallyExpanded = true,
            confirmValueChange = { target -> !reportSending || target != SheetValue.Hidden },
        )
        ModalBottomSheet(
            onDismissRequest = { if (!reportSending) closeReportSheet() },
            sheetState = sheetState,
            modifier = Modifier.testTag("diagnostics-report-sheet"),
        ) {
            Column(
                Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 24.dp)
                    .padding(bottom = 16.dp),
            ) {
                val result = reportResult
                if (result == null) {
                    DiagnosticsReportForm(
                        ingestHost = ingestHost,
                        sending = reportSending,
                        selectedCategory = selectedCategory,
                        topicRequiredError = topicRequiredError,
                        uploadError = reportUploadError,
                        onSelectCategory = { category ->
                            selectedCategory = category
                            topicRequiredError = false
                        },
                        onSend = { sendSelectedReport() },
                        onCancel = { closeReportSheet() },
                    )
                } else {
                    DiagnosticsReportSuccess(
                        result = result,
                        clipboard = clipboard,
                        onDone = { closeReportSheet() },
                    )
                }
            }
        }
    }
}

@Composable
private fun DiagnosticsReportForm(
    ingestHost: String,
    sending: Boolean,
    selectedCategory: DiagnosticReportCategory?,
    topicRequiredError: Boolean,
    uploadError: Boolean,
    onSelectCategory: (DiagnosticReportCategory) -> Unit,
    onSend: () -> Unit,
    onCancel: () -> Unit,
) {
    Text(
        stringResource(R.string.peppy_diagnostics_send_report_title),
        Modifier.semantics { heading() }.testTag("diagnostics-report-sheet-title"),
        style = MaterialTheme.typography.titleLarge,
    )
    Text(
        stringResource(R.string.peppy_diagnostics_send_report_disclosure, ingestHost),
        Modifier.padding(top = 8.dp).testTag("diagnostics-report-disclosure"),
        style = MaterialTheme.typography.bodyMedium,
    )
    Text(
        stringResource(R.string.peppy_diagnostics_report_topic),
        Modifier.padding(top = 16.dp),
        style = MaterialTheme.typography.titleSmall,
    )
    Column(Modifier.fillMaxWidth().selectableGroup().testTag("diagnostics-report-topic")) {
        DiagnosticReportCategory.entries.forEach { category ->
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .selectable(
                        selected = selectedCategory == category,
                        enabled = !sending,
                        role = Role.RadioButton,
                        onClick = { onSelectCategory(category) },
                    )
                    .testTag("diagnostics-report-topic-${category.wireName}"),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                RadioButton(selected = selectedCategory == category, onClick = null, enabled = !sending)
                Text(
                    stringResource(category.labelRes()),
                    Modifier.padding(start = 8.dp),
                    style = MaterialTheme.typography.bodyLarge,
                )
            }
        }
    }
    if (topicRequiredError) {
        Text(
            stringResource(R.string.peppy_diagnostics_report_topic_required),
            Modifier
                .padding(top = 8.dp)
                .testTag("diagnostics-report-topic-error")
                .semantics { liveRegion = LiveRegionMode.Polite },
            color = MaterialTheme.colorScheme.error,
            style = MaterialTheme.typography.bodyMedium,
        )
    }
    if (uploadError) {
        Text(
            stringResource(R.string.peppy_diagnostics_error_upload),
            Modifier
                .padding(top = 8.dp)
                .testTag("diagnostics-report-error")
                .semantics { liveRegion = LiveRegionMode.Assertive },
            color = MaterialTheme.colorScheme.error,
            style = MaterialTheme.typography.bodyMedium,
        )
    }
    if (LocalDensity.current.fontScale > LARGE_FONT_SCALE) {
        Column(
            Modifier.fillMaxWidth().padding(top = 16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            ReportCancelButton(sending, onCancel, Modifier.fillMaxWidth())
            ReportSendButton(sending, onSend, Modifier.fillMaxWidth())
        }
    } else {
        Row(
            Modifier.fillMaxWidth().padding(top = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        ) {
            ReportCancelButton(sending, onCancel, Modifier)
            ReportSendButton(sending, onSend, Modifier)
        }
    }
}

@Composable
private fun ReportCancelButton(sending: Boolean, onCancel: () -> Unit, modifier: Modifier) {
    OutlinedButton(
        onClick = onCancel,
        enabled = !sending,
        modifier = modifier.testTag("diagnostics-report-cancel"),
    ) { Text(stringResource(R.string.peppy_cancel)) }
}

@Composable
private fun ReportSendButton(sending: Boolean, onSend: () -> Unit, modifier: Modifier) {
    Button(
        onClick = onSend,
        enabled = !sending,
        modifier = modifier.testTag("diagnostics-report-send"),
    ) {
        if (sending) {
            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            Spacer(Modifier.width(8.dp))
            Text(stringResource(R.string.peppy_diagnostics_report_sending))
        } else {
            Text(stringResource(R.string.peppy_diagnostics_send_report))
        }
    }
}

@Composable
private fun DiagnosticsReportSuccess(
    result: DiagnosticsReportResult,
    clipboard: ClipboardManager?,
    onDone: () -> Unit,
) {
    val uriHandler = LocalUriHandler.current
    val headingFocus = remember { FocusRequester() }
    var copied by remember { mutableStateOf(false) }
    var copyFailed by remember { mutableStateOf(false) }
    var feedbackOpenFailed by remember { mutableStateOf(false) }
    val feedbackUrl = diagnosticsFeedbackUrl(result.reportId)
    val opensInBrowser = stringResource(R.string.peppy_about_opens_in_browser)
    val feedbackLabel = stringResource(R.string.peppy_diagnostics_report_feedback)

    LaunchedEffect(Unit) { headingFocus.requestFocus() }
    LaunchedEffect(copied) {
        if (copied) {
            delay(REPORT_COPIED_MS)
            copied = false
        }
    }

    Column(Modifier.fillMaxWidth().testTag("diagnostics-report-result")) {
        Text(
            stringResource(R.string.peppy_diagnostics_report_sent_title),
            Modifier
                .focusRequester(headingFocus)
                .focusable()
                .semantics {
                    heading()
                    liveRegion = LiveRegionMode.Polite
                }
                .testTag("diagnostics-report-result-title"),
            style = MaterialTheme.typography.titleLarge,
        )
        Text(
            stringResource(R.string.peppy_diagnostics_report_sent_body),
            Modifier.padding(top = 8.dp),
            style = MaterialTheme.typography.bodyMedium,
        )
        Text(
            stringResource(R.string.peppy_diagnostics_report_reference),
            Modifier.padding(top = 16.dp),
            style = MaterialTheme.typography.labelMedium,
        )
        SelectionContainer {
            Text(
                result.reportId,
                Modifier.testTag("diagnostics-report-reference"),
                style = MaterialTheme.typography.titleLarge.copy(fontFeatureSettings = "tnum"),
                fontWeight = FontWeight.SemiBold,
            )
        }
        OutlinedButton(
            onClick = {
                copyFailed = !copyReportId(clipboard, result.reportId)
                copied = !copyFailed
            },
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp).testTag("diagnostics-report-copy"),
        ) {
            Text(stringResource(if (copied) R.string.peppy_diagnostics_report_copied else R.string.peppy_diagnostics_report_copy_id))
        }
        if (copyFailed) {
            Text(
                stringResource(R.string.peppy_diagnostics_report_copy_failed),
                Modifier
                    .padding(top = 8.dp)
                    .testTag("diagnostics-report-copy-error")
                    .semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        OutlinedButton(
            onClick = { feedbackOpenFailed = !openUriSafely(uriHandler, feedbackUrl) },
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 8.dp)
                .semantics { contentDescription = "$feedbackLabel, $opensInBrowser" }
                .testTag("diagnostics-report-feedback"),
        ) {
            Icon(Icons.AutoMirrored.Filled.OpenInNew, contentDescription = null, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(8.dp))
            Text(feedbackLabel)
        }
        if (feedbackOpenFailed) {
            Text(
                stringResource(R.string.peppy_diagnostics_report_feedback_open_failed),
                Modifier
                    .padding(top = 8.dp)
                    .testTag("diagnostics-report-feedback-error")
                    .semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        Text(
            stringResource(R.string.peppy_diagnostics_report_feedback_note),
            Modifier.padding(top = 8.dp).testTag("diagnostics-report-feedback-note"),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Button(
            onClick = onDone,
            modifier = Modifier.fillMaxWidth().padding(top = 16.dp).testTag("diagnostics-report-done"),
        ) { Text(stringResource(R.string.peppy_diagnostics_report_done)) }
    }
}

/** Returns false when there is no clipboard or the copy throws, so the caller can show the failure instead of "Copied". */
private fun copyReportId(clipboard: ClipboardManager?, reportId: String): Boolean {
    if (clipboard == null) return false
    return try {
        clipboard.setPrimaryClip(ClipData.newPlainText("diagnostic-reference", reportId))
        true
    } catch (_: RuntimeException) {
        false
    }
}

/** Returns false when no app can open the URL (no browser installed), instead of crashing. */
private fun openUriSafely(uriHandler: UriHandler, url: String): Boolean = try {
    uriHandler.openUri(url)
    true
} catch (_: RuntimeException) {
    false
}
