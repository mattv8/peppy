package dev.peppy.mobile.pluginrules

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.core.text.BidiFormatter
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import dev.peppy.mobile.R
import dev.peppy.mobile.gateway.GatewayAccountDevice
import dev.peppy.mobile.security.DeviceAuthenticator
import dev.peppy.mobile.ui.AttentionCallout
import dev.peppy.mobile.ui.DetailPage
import dev.peppy.mobile.ui.DetailsStatusRow
import dev.peppy.mobile.ui.InfoSpec
import dev.peppy.mobile.ui.PageChrome
import dev.peppy.mobile.ui.SettingToggleRow
import dev.peppy.mobile.ui.SettingsGroup
import dev.peppy.mobile.ui.TextRow

/** Level 2: one rule set. Opening it marks the entry as seen, which clears its New badge. */
@Composable
internal fun PluginRulesEntryPage(
    port: PluginRulesPort,
    entryKey: PluginRuleEntryKey,
    devices: List<GatewayAccountDevice>?,
    authenticator: DeviceAuthenticator,
    onBack: () -> Unit,
) {
    val controller = rememberPluginRulesController(port)
    val text = rememberPluginRuleText()
    val context = LocalContext.current
    val load = controller.load
    val overview = (load as? PluginRulesLoad.Loaded)?.overview
    val entry = overview?.entries?.firstOrNull { it.key == entryKey }
    val unopened = entry?.let { it.isPowered && it.unopenedSendPower } == true
    LaunchedEffect(entryKey, unopened) { if (unopened) controller.markOpened(entryKey) }
    val phrases = remember(overview, devices, text) {
        overview?.let { text.setUpPhrases(it.entries, devices) { changedAt -> formatSetUpDate(context, changedAt) } }.orEmpty()
    }
    val loadedName = entry?.pluginName
    var knownName by rememberSaveable(entryKey) { mutableStateOf<String?>(null) }
    LaunchedEffect(loadedName) { loadedName?.let { knownName = it } }
    val title = (loadedName ?: knownName)?.let { BidiFormatter.getInstance().unicodeWrap(it) }
        ?: stringResource(R.string.peppy_plugin_rules_title)

    DetailPage(PageChrome(title = title, tag = "plugin-rules-entry-page", onBack = onBack)) {
        val shownError = controller.error ?: if (load == PluginRulesLoad.Failed) PluginRulesError.LOAD_FAILED else null
        shownError?.let { PluginRulesErrorText(it, "plugin-rules-entry-error") }
        when (load) {
            PluginRulesLoad.Failed -> PluginRulesRetryButton("plugin-rules-entry-retry") { controller.refresh() }
            PluginRulesLoad.Loading -> {
                EntrySwitchGroup(entry = null, masterEnabled = null, phrase = null, busy = controller.busy) {}
                Text(
                    stringResource(R.string.peppy_plugin_rules_loading),
                    Modifier.testTag("plugin-rules-entry-loading"),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            is PluginRulesLoad.Loaded -> if (entry == null) {
                Text(
                    stringResource(R.string.peppy_plugin_rules_entry_gone),
                    Modifier.testTag("plugin-rules-entry-gone").semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.bodyMedium,
                )
            } else {
                EntrySwitchGroup(
                    entry = entry,
                    masterEnabled = overview.masterEnabled,
                    phrase = phrases[entry.key],
                    busy = controller.busy,
                ) { enabled -> controller.setEntry(entryKey, enabled, authenticator) }
                EntryStateCallout(entry, devices, text)
                if (entry.isReadable) {
                    RulesGroup(entry, text)
                    ReportsGroup(entry)
                }
                ActivityGroup(entry)
                EntryHint(entry, devices, text)
            }
        }
    }
}

@Composable
private fun EntrySwitchGroup(
    entry: PluginRuleEntry?,
    masterEnabled: Boolean?,
    phrase: String?,
    busy: Boolean,
    onChange: (Boolean) -> Unit,
) {
    SettingsGroup(tag = "plugin-rules-entry-switch-group", title = null, showDivider = false) {
        SettingToggleRow(
            title = stringResource(R.string.peppy_plugin_rules_entry_switch),
            checked = entry?.enabled == true,
            enabled = entry != null && !busy,
            onCheckedChange = onChange,
            tag = "plugin-rules-entry-switch",
            subtitle = phrase,
        )
        if (masterEnabled == false) {
            Text(
                stringResource(R.string.peppy_plugin_rules_entry_master_off),
                Modifier.testTag("plugin-rules-entry-master-off"),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (masterEnabled != false && entry != null && !entry.enabled && entry.canHold) {
            Text(
                stringResource(R.string.peppy_plugin_rules_entry_off_held),
                Modifier.testTag("plugin-rules-entry-off-note"),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun EntryStateCallout(entry: PluginRuleEntry, devices: List<GatewayAccountDevice>?, text: PluginRuleText) {
    when (entry.status) {
        PluginRuleEntryStatus.INVALID -> AttentionCallout(
            tag = "plugin-rules-entry-invalid",
            text = computerName(entry, devices, text)?.let { stringResource(R.string.peppy_plugin_rules_invalid_named, it) }
                ?: stringResource(R.string.peppy_plugin_rules_invalid_unnamed),
        )
        PluginRuleEntryStatus.OVER_LIMIT -> AttentionCallout(
            tag = "plugin-rules-entry-over-limit",
            text = stringResource(R.string.peppy_plugin_rules_over_limit),
        )
        PluginRuleEntryStatus.ACTIVE, PluginRuleEntryStatus.SWITCHED_OFF -> Unit
    }
}

@Composable
private fun RulesGroup(entry: PluginRuleEntry, text: PluginRuleText) {
    SettingsGroup(tag = "plugin-rules-entry-does-group", title = stringResource(R.string.peppy_plugin_rules_group_does)) {
        entry.rules.forEach { rule -> RuleRow(rule, entry.pluginName, text) }
        if (entry.hasReceiveRules) {
            Text(
                stringResource(R.string.peppy_plugin_rules_safety_received),
                Modifier.testTag("plugin-rules-entry-safety"),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun RuleRow(rule: PluginRule, pluginName: String, text: PluginRuleText) {
    val label = text.label(rule, pluginName)
    val fullValues = text.fullValues(rule)
    TextRow(
        tag = "plugin-rules-rule-${rule.id}",
        label = label,
        summary = text.summary(rule, pluginName),
        info = fullValues?.let {
            InfoSpec(
                title = stringResource(R.string.peppy_plugin_rules_values_title),
                body = it,
                tag = "plugin-rules-rule-${rule.id}-info",
                topic = label,
            )
        },
    )
}

@Composable
private fun ReportsGroup(entry: PluginRuleEntry) {
    SettingsGroup(tag = "plugin-rules-entry-reports-group", title = stringResource(R.string.peppy_plugin_rules_group_reports)) {
        DetailsStatusRow(
            tag = "plugin-rules-entry-reports-matches",
            label = stringResource(R.string.peppy_plugin_rules_reports_matches),
            value = stringResource(if (entry.reportsMatches) R.string.peppy_plugin_rules_yes else R.string.peppy_plugin_rules_no),
        )
    }
}

@Composable
private fun ActivityGroup(entry: PluginRuleEntry) {
    val context = LocalContext.current
    val changedAt = entry.changedAtMs
    if (!entry.isReadable && changedAt == null) return
    SettingsGroup(tag = "plugin-rules-entry-activity-group", title = stringResource(R.string.peppy_plugin_rules_group_activity)) {
        if (entry.isReadable && entry.hasReceiveRules) {
            DetailsStatusRow(
                tag = "plugin-rules-activity-organized",
                label = stringResource(R.string.peppy_plugin_rules_activity_organized),
                value = entry.organized7d.toString(),
            )
        }
        if (entry.isReadable && entry.canHold) {
            DetailsStatusRow(
                tag = "plugin-rules-activity-held",
                label = stringResource(R.string.peppy_plugin_rules_activity_held),
                value = entry.held7d.toString(),
            )
        }
        if (entry.isReadable && entry.canRefuse) {
            DetailsStatusRow(
                tag = "plugin-rules-activity-refused",
                label = stringResource(R.string.peppy_plugin_rules_activity_refused),
                value = entry.refused7d.toString(),
            )
        }
        if (changedAt != null) {
            DetailsStatusRow(
                tag = "plugin-rules-activity-changed",
                label = stringResource(R.string.peppy_plugin_rules_last_changed),
                value = formatChangedAt(context, changedAt),
            )
        }
    }
}

@Composable
private fun EntryHint(entry: PluginRuleEntry, devices: List<GatewayAccountDevice>?, text: PluginRuleText) {
    val name = computerName(entry, devices, text)
    val hint = if (name != null) {
        stringResource(R.string.peppy_plugin_rules_entry_hint_named, name)
    } else {
        stringResource(R.string.peppy_plugin_rules_entry_hint_unnamed)
    }
    Text(
        hint,
        Modifier.testTag("plugin-rules-entry-hint"),
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

private fun computerName(entry: PluginRuleEntry, devices: List<GatewayAccountDevice>?, text: PluginRuleText): String? =
    text.computerName(entry.key.writerDeviceId, devices)

/** Routes the Account tab's plugin-rules screens. Back from an entry returns to the list; back from the list closes it. */
@Composable
internal fun PluginRulesScreen(
    route: PluginRulesRoute,
    port: PluginRulesPort,
    devices: List<GatewayAccountDevice>?,
    authenticator: DeviceAuthenticator,
    onRouteChange: (PluginRulesRoute) -> Unit,
) {
    when (route) {
        PluginRulesRoute.Closed -> Unit
        PluginRulesRoute.Plugins -> PluginRulesListPage(
            port = port,
            devices = devices,
            authenticator = authenticator,
            onBack = { onRouteChange(PluginRulesRoute.Closed) },
            onOpenEntry = { key -> onRouteChange(PluginRulesRoute.Entry(key)) },
        )
        is PluginRulesRoute.Entry -> PluginRulesEntryPage(
            port = port,
            entryKey = route.key,
            devices = devices,
            authenticator = authenticator,
            onBack = { onRouteChange(PluginRulesRoute.Plugins) },
        )
    }
}
