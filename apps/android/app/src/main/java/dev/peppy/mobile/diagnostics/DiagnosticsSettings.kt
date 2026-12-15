package dev.peppy.mobile.diagnostics

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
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
import dev.peppy.mobile.BuildConfig
import dev.peppy.mobile.R
import dev.peppy.mobile.approval.actions
import dev.peppy.mobile.ui.ActionRow
import dev.peppy.mobile.ui.ConsentSheet
import dev.peppy.mobile.ui.DetailsStatusRow
import dev.peppy.mobile.ui.InfoButton
import dev.peppy.mobile.ui.SettingToggleRow
import dev.peppy.mobile.ui.SettingsGroup
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal data class DiagnosticsActions(
    val canShare: Boolean,
    val canClear: Boolean,
)

internal fun diagnosticsActions(state: DiagnosticsState) = DiagnosticsActions(
    canShare = state.bytes > 0 && !state.busy,
    canClear = state.bytes > 0 && !state.busy,
)

internal fun diagnosticsSize(bytes: Long): String = when {
    bytes < 1024 -> "$bytes B"
    bytes < 1024 * 1024 -> "${bytes / 1024} KiB"
    else -> String.format(java.util.Locale.US, "%.1f MiB", bytes / (1024.0 * 1024.0))
}

internal fun diagnosticsShareIntent(uri: Uri): Intent = Intent(Intent.ACTION_SEND).apply {
    type = "text/plain"
    putExtra(Intent.EXTRA_STREAM, uri)
    clipData = ClipData.newRawUri("diagnostic-log", uri)
    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
}

internal fun launchDiagnosticsShareIfCurrent(
    uri: Uri,
    isCurrent: (Uri) -> Boolean,
    launch: (Intent) -> Unit,
) {
    if (isCurrent(uri)) launch(Intent.createChooser(diagnosticsShareIntent(uri), null))
}

private const val DIAGNOSTIC_REFERENCE_ISSUE_PREFIX = "Diagnostic reference: "
private const val GITHUB_PLATFORM_PLAY = "Android (Google Play)"
private const val GITHUB_PLATFORM_APK = "Android (GitHub APK)"
private const val REPORT_COPIED_MS = 2_000L
private const val LARGE_FONT_SCALE = 1.15f

/** Builds the prefilled GitHub feedback URL. Query values are encoded by [Uri.Builder], never concatenated. */
internal fun buildDiagnosticsGithubUrl(reportId: String, isPlay: Boolean, appVersion: String): String =
    Uri.Builder()
        .scheme("https")
        .authority("github.com")
        .appendPath("mattv8")
        .appendPath("peppy")
        .appendPath("issues")
        .appendPath("new")
        .appendQueryParameter("template", "beta-feedback.yml")
        .appendQueryParameter("platform", if (isPlay) GITHUB_PLATFORM_PLAY else GITHUB_PLATFORM_APK)
        .appendQueryParameter("app-version", appVersion)
        .appendQueryParameter("what-happened", "$DIAGNOSTIC_REFERENCE_ISSUE_PREFIX$reportId\n\n")
        .build()
        .toString()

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
 * [isPlay] picks the Play or APK label for the GitHub feedback link.
 */
@Composable
internal fun DiagnosticsSettings(unlocked: Boolean = true, isPlay: Boolean = false) {
    val state by DiagnosticsController.state.collectAsState()
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    DiagnosticsSettingsContent(
        state = state,
        onEnabledChanged = DiagnosticsController::setEnabled,
        onShare = {
            scope.launch {
                val uri = withContext(Dispatchers.IO) { DiagnosticsController.export() } ?: return@launch
                launchDiagnosticsShareIfCurrent(uri, DiagnosticsController::isExportCurrent, context::startActivity)
            }
        },
        onClear = {
            scope.launch {
                withContext(Dispatchers.IO) { DiagnosticsController.clear() }
            }
        },
        unlocked = unlocked,
        isPlay = isPlay,
        appVersion = BuildConfig.VERSION_NAME,
        onAutoShareChanged = { enabled -> DiagnosticsController.setAutoShare(context, enabled) },
        onSendReport = { category -> DiagnosticsController.sendReport(category) },
        onDismissUploadError = { DiagnosticsController.clearUploadError() },
    )
}

@OptIn(ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
internal fun DiagnosticsSettingsContent(
    state: DiagnosticsState,
    onEnabledChanged: (Boolean) -> Unit,
    onShare: () -> Unit,
    onClear: () -> Unit,
    unlocked: Boolean = true,
    isPlay: Boolean = false,
    appVersion: String = "",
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
    val verboseLoggingLabel = stringResource(R.string.peppy_diagnostics_verbose_sync_logging)
    val workingLabel = stringResource(R.string.peppy_diagnostics_working)
    val ingestHost = state.ingestHost?.takeIf { it.isNotBlank() }
    val showRemoteReport = state.canSendReport && ingestHost != null
    val showAutoShare = state.canSendReport && state.canAutoShare && ingestHost != null
    val autoShareLockedOff = !unlocked && !state.autoShareEnabled
    val groupError = state.error?.takeUnless { it == DiagnosticsError.UPLOAD && sheetOwnsUploadError }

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

    SettingsGroup(
        "diagnostics-section",
        stringResource(R.string.peppy_diagnostics_title),
    ) {
        SettingToggleRow(
            title = verboseLoggingLabel,
            tag = "diagnostics-verbose-sync-logging",
            checked = state.enabled || state.autoShareEnabled,
            enabled = !state.busy && !state.autoShareEnabled,
            onCheckedChange = onEnabledChanged,
            subtitle = when {
                state.autoShareEnabled -> stringResource(R.string.peppy_diagnostics_verbose_locked_hint)
                state.enabled -> stringResource(R.string.peppy_diagnostics_recording)
                else -> stringResource(R.string.peppy_settings_off)
            },
            titleTrailing = {
                InfoButton(
                    topic = verboseLoggingLabel,
                    title = verboseLoggingLabel,
                    body = stringResource(R.string.peppy_diagnostics_verbose_sync_logging_hint) + "\n\n" + stringResource(R.string.peppy_diagnostics_overhead),
                    tag = "info-diagnostics-section",
                )
            },
        )
        if (showAutoShare) {
            val expiresAtMs = state.autoShareExpiresAtMs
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
                            DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(expiresAtMs)),
                        )
                        state.autoShareEnabled -> stringResource(R.string.peppy_diagnostics_auto_share_on)
                        else -> stringResource(R.string.peppy_diagnostics_auto_share_hint_off, ingestHost)
                    },
                    subtitleTag = if (autoShareLockedOff) "diagnostics-auto-share-locked-hint" else "diagnostics-auto-share-subtitle",
                )
            }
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
        Text(
            stringResource(R.string.peppy_diagnostics_privacy),
            Modifier.padding(vertical = 8.dp).testTag("diagnostics-privacy-text"),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (showRemoteReport) {
            Text(
                stringResource(R.string.peppy_diagnostics_privacy_remote, ingestHost),
                Modifier.padding(bottom = 8.dp).testTag("diagnostics-privacy-remote-text"),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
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
                    Modifier.padding(bottom = 4.dp).testTag("diagnostics-send-report-empty"),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        groupError?.let { error ->
            Text(
                stringResource(
                    when (error) {
                        DiagnosticsError.STORAGE -> R.string.peppy_diagnostics_error_storage
                        DiagnosticsError.EXPORT -> R.string.peppy_diagnostics_error_export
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
                onClick = onShare,
                enabled = actions.canShare,
                modifier = Modifier.testTag("diagnostics-share-log"),
            ) { Text(stringResource(R.string.peppy_diagnostics_share_log)) }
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
                        isPlay = isPlay,
                        appVersion = appVersion,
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
    isPlay: Boolean,
    appVersion: String,
    onDone: () -> Unit,
) {
    val uriHandler = LocalUriHandler.current
    val headingFocus = remember { FocusRequester() }
    var copied by remember { mutableStateOf(false) }
    var copyFailed by remember { mutableStateOf(false) }
    var githubOpenFailed by remember { mutableStateOf(false) }
    val githubUrl = buildDiagnosticsGithubUrl(result.reportId, isPlay, appVersion)
    val opensInBrowser = stringResource(R.string.peppy_about_opens_in_browser)
    val githubLabel = stringResource(R.string.peppy_diagnostics_report_github)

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
            onClick = { githubOpenFailed = !openUriSafely(uriHandler, githubUrl) },
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 8.dp)
                .semantics { contentDescription = "$githubLabel, $opensInBrowser" }
                .testTag("diagnostics-report-github"),
        ) {
            Icon(Icons.AutoMirrored.Filled.OpenInNew, contentDescription = null, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(8.dp))
            Text(githubLabel)
        }
        if (githubOpenFailed) {
            Text(
                stringResource(R.string.peppy_diagnostics_report_github_open_failed),
                Modifier
                    .padding(top = 8.dp)
                    .testTag("diagnostics-report-github-error")
                    .semantics { liveRegion = LiveRegionMode.Assertive },
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        Text(
            stringResource(R.string.peppy_diagnostics_report_github_note),
            Modifier.padding(top = 8.dp).testTag("diagnostics-report-github-note"),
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
