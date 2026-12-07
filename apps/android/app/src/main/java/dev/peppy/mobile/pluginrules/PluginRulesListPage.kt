package dev.peppy.mobile.pluginrules

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Extension
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.core.text.BidiFormatter
import dev.peppy.mobile.R
import dev.peppy.mobile.gateway.GatewayAccountDevice
import dev.peppy.mobile.security.DeviceAuthenticator
import dev.peppy.mobile.ui.BadgeSpec
import dev.peppy.mobile.ui.BadgeTone
import dev.peppy.mobile.ui.DetailPage
import dev.peppy.mobile.ui.InfoButton
import dev.peppy.mobile.ui.NavigationRow
import dev.peppy.mobile.ui.PageChrome
import dev.peppy.mobile.ui.SettingToggleRow
import dev.peppy.mobile.ui.SettingsGroup

internal fun pluginRuleEntryTag(key: PluginRuleEntryKey): String = "plugin-rules-entry-${key.pluginId}-${key.writerDeviceId}"

/** Level 1: the master switch and one row per rule set on this phone. */
@Composable
internal fun PluginRulesListPage(
    port: PluginRulesPort,
    devices: List<GatewayAccountDevice>?,
    authenticator: DeviceAuthenticator,
    onBack: () -> Unit,
    onOpenEntry: (PluginRuleEntryKey) -> Unit,
) {
    val controller = rememberPluginRulesController(port)
    val text = rememberPluginRuleText()
    val context = LocalContext.current
    val load = controller.load
    val overview = (load as? PluginRulesLoad.Loaded)?.overview
    val phrases = remember(overview, devices, text) {
        overview?.let { text.setUpPhrases(it.entries, devices) { changedAt -> formatSetUpDate(context, changedAt) } }.orEmpty()
    }

    DetailPage(PageChrome(title = stringResource(R.string.peppy_plugin_rules_title), tag = "plugin-rules-page", onBack = onBack)) {
        val shownError = controller.error ?: if (load == PluginRulesLoad.Failed) PluginRulesError.LOAD_FAILED else null
        shownError?.let { PluginRulesErrorText(it, "plugin-rules-error") }
        if (load == PluginRulesLoad.Failed) {
            PluginRulesRetryButton("plugin-rules-retry") { controller.refresh() }
        }
        SettingsGroup(tag = "plugin-rules-master-group", title = null, showDivider = false) {
            SettingToggleRow(
                title = stringResource(R.string.peppy_plugin_rules_master_label),
                checked = overview?.masterEnabled == true,
                enabled = overview != null && !controller.busy,
                onCheckedChange = { enabled -> controller.setMaster(enabled, authenticator) },
                tag = "plugin-rules-master",
                subtitle = overview?.let { masterSubtitle(it.masterEnabled) },
                titleTrailing = {
                    InfoButton(
                        topic = stringResource(R.string.peppy_plugin_rules_title),
                        title = stringResource(R.string.peppy_plugin_rules_help_title),
                        body = stringResource(R.string.peppy_plugin_rules_help_body),
                        tag = "plugin-rules-master-info",
                    )
                },
            )
        }
        if (load != PluginRulesLoad.Failed) {
            SettingsGroup(tag = "plugin-rules-list-group", title = stringResource(R.string.peppy_plugin_rules_group_plugins)) {
                when {
                    overview == null -> Text(
                        stringResource(R.string.peppy_plugin_rules_loading),
                        Modifier.testTag("plugin-rules-loading"),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    overview.entries.isEmpty() -> Text(
                        stringResource(R.string.peppy_plugin_rules_empty),
                        Modifier.testTag("plugin-rules-empty"),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    else -> sortedForList(overview.entries, phrases).forEach { entry ->
                        PluginRuleEntryRow(entry, overview.masterEnabled, phrases[entry.key].orEmpty(), onOpen = { onOpenEntry(entry.key) })
                    }
                }
            }
        }
        if (overview != null) {
            Text(
                stringResource(R.string.peppy_plugin_rules_managed_hint),
                Modifier.testTag("plugin-rules-hint"),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/** The Account tab's row. Hidden until the overview loads, and when no rule set exists on this phone. */
@Composable
internal fun PluginRulesAccountRow(port: PluginRulesPort, onOpen: () -> Unit) {
    val controller = rememberPluginRulesController(port)
    val overview = (controller.load as? PluginRulesLoad.Loaded)?.overview ?: return
    if (overview.entries.isEmpty()) return
    val count = overview.entries.size
    val summary = when {
        !overview.masterEnabled -> stringResource(R.string.peppy_settings_off)
        count == 1 -> stringResource(R.string.peppy_plugin_rules_row_summary_one)
        else -> stringResource(R.string.peppy_plugin_rules_row_summary_many, count)
    }
    val attention = if (overview.entries.any { it.isPowered && it.unopenedSendPower }) {
        stringResource(R.string.peppy_plugin_rules_attention_new)
    } else {
        null
    }
    NavigationRow(
        tag = "account-plugin-rules-row",
        label = stringResource(R.string.peppy_plugin_rules_title),
        onClick = onOpen,
        icon = Icons.Default.Extension,
        summary = summary,
        attention = attention,
    )
}

@Composable
private fun masterSubtitle(masterEnabled: Boolean): String = stringResource(
    if (masterEnabled) R.string.peppy_plugin_rules_master_on else R.string.peppy_plugin_rules_master_off,
)

private fun sortedForList(entries: List<PluginRuleEntry>, phrases: Map<PluginRuleEntryKey, String>): List<PluginRuleEntry> =
    entries.sortedWith(
        compareBy<PluginRuleEntry>(
            { it.pluginName.lowercase() },
            { phrases[it.key].orEmpty() },
            { it.key.writerDeviceId },
        ),
    )

@Composable
private fun PluginRuleEntryRow(entry: PluginRuleEntry, masterEnabled: Boolean, phrase: String, onOpen: () -> Unit) {
    NavigationRow(
        tag = pluginRuleEntryTag(entry.key),
        label = BidiFormatter.getInstance().unicodeWrap(entry.pluginName),
        onClick = onOpen,
        summary = phrase,
        badges = entryBadges(entry, masterEnabled),
        labelMaxLines = 2,
        summaryMaxLines = 2,
    )
}

/** Badges in priority order: New, then state, then powers, then the rule count. */
@Composable
private fun entryBadges(entry: PluginRuleEntry, masterEnabled: Boolean): List<BadgeSpec> {
    val tag = pluginRuleEntryTag(entry.key)
    val newText = stringResource(R.string.peppy_plugin_rules_attention_new)
    val notUsedText = stringResource(R.string.peppy_plugin_rules_badge_not_used)
    val offText = stringResource(R.string.peppy_settings_off)
    val refuseText = stringResource(R.string.peppy_plugin_rules_badge_refuse)
    val holdText = stringResource(R.string.peppy_plugin_rules_badge_hold)
    val countText = if (entry.rules.size == 1) {
        stringResource(R.string.peppy_plugin_rules_rule_count_one)
    } else {
        stringResource(R.string.peppy_plugin_rules_rule_count_many, entry.rules.size)
    }
    return buildList {
        if (entry.isPowered && entry.unopenedSendPower) add(BadgeSpec(newText, "$tag-new", BadgeTone.WARNING))
        if (!entry.isValid) {
            add(BadgeSpec(notUsedText, "$tag-not-used", BadgeTone.WARNING))
        } else if (!entry.enabled || !masterEnabled) {
            add(BadgeSpec(offText, "$tag-off"))
        }
        if (entry.isReadable) {
            if (entry.canRefuse) add(BadgeSpec(refuseText, "$tag-refuse"))
            if (entry.canHold) add(BadgeSpec(holdText, "$tag-hold"))
            add(BadgeSpec(countText, "$tag-rules"))
        }
    }
}

@Composable
internal fun PluginRulesErrorText(error: PluginRulesError, tag: String) {
    Text(
        stringResource(error.messageResource()),
        Modifier.testTag(tag).semantics { liveRegion = LiveRegionMode.Polite },
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.error,
    )
}

@Composable
internal fun PluginRulesRetryButton(tag: String, onRetry: () -> Unit) {
    OutlinedButton(onClick = onRetry, modifier = Modifier.testTag(tag)) {
        Text(stringResource(R.string.peppy_toggle_android_retry))
    }
}

private fun PluginRulesError.messageResource(): Int = when (this) {
    PluginRulesError.LOAD_FAILED -> R.string.peppy_plugin_rules_load_failed
    PluginRulesError.SAVE_FAILED -> R.string.peppy_plugin_rules_save_failed
    PluginRulesError.LOCK_REQUIRED -> R.string.peppy_plugin_rules_error_lock_required
}
