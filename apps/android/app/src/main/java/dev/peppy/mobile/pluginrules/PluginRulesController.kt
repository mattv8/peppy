package dev.peppy.mobile.pluginrules

import android.content.Context
import android.text.format.DateFormat
import android.text.format.DateUtils
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.core.text.BidiFormatter
import dev.peppy.mobile.R
import dev.peppy.mobile.security.DeviceAuthOutcome
import dev.peppy.mobile.security.DeviceAuthenticator
import kotlin.coroutines.cancellation.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal sealed interface PluginRulesLoad {
    data object Loading : PluginRulesLoad

    data object Failed : PluginRulesLoad

    data class Loaded(val overview: PluginRulesOverview) : PluginRulesLoad
}

internal enum class PluginRulesError { LOAD_FAILED, SAVE_FAILED, LOCK_REQUIRED }

/**
 * Reads and writes the port on Dispatchers.IO and holds what the pages show. Compose never calls the port itself.
 * Turning a switch on asks for device authentication first; turning one off needs nothing.
 */
internal class PluginRulesController(
    private val port: PluginRulesPort,
    private val scope: CoroutineScope,
    private val clock: () -> Long = { System.currentTimeMillis() },
) {
    var load: PluginRulesLoad by mutableStateOf(PluginRulesLoad.Loading)
        private set

    var busy: Boolean by mutableStateOf(false)
        private set

    var error: PluginRulesError? by mutableStateOf(null)
        private set

    private var writeEpoch = 0

    fun refresh() {
        val startedAt = writeEpoch
        scope.launch {
            val read = readLoad()
            if (startedAt == writeEpoch) load = read
        }
    }

    fun clearLockRequired() {
        if (error == PluginRulesError.LOCK_REQUIRED) error = null
    }

    suspend fun markOpened(key: PluginRuleEntryKey) {
        withContext(Dispatchers.IO) { callPort { port.markEntryOpened(key) } }
    }

    fun setMaster(enabled: Boolean, authenticator: DeviceAuthenticator) {
        change(enabled, authenticator) { port.setMasterEnabled(enabled, clock()) }
    }

    fun setEntry(key: PluginRuleEntryKey, enabled: Boolean, authenticator: DeviceAuthenticator) {
        change(enabled, authenticator) { port.setEntryEnabled(key, enabled, clock()) }
    }

    private fun change(enabled: Boolean, authenticator: DeviceAuthenticator, write: () -> PluginRulesOverview?) {
        if (busy) return
        busy = true
        error = null
        scope.launch {
            try {
                if (enabled && !mayEnable(authenticator)) return@launch
                writeEpoch++
                val written = withContext(Dispatchers.IO) { callPort(write) }
                writeEpoch++
                if (written == null) error = PluginRulesError.SAVE_FAILED
                load = if (written == null) readLoad() else PluginRulesLoad.Loaded(written)
            } finally {
                busy = false
            }
        }
    }

    private suspend fun mayEnable(authenticator: DeviceAuthenticator): Boolean =
        when (authenticator.authenticate()) {
            DeviceAuthOutcome.AUTHENTICATED -> true
            DeviceAuthOutcome.LOCK_REQUIRED -> {
                error = PluginRulesError.LOCK_REQUIRED
                false
            }
            DeviceAuthOutcome.CANCELLED, DeviceAuthOutcome.FAILED -> false
        }

    private suspend fun readLoad(): PluginRulesLoad = withContext(Dispatchers.IO) {
        val overview = callPort { port.overview(clock()) }
        if (overview == null) PluginRulesLoad.Failed else PluginRulesLoad.Loaded(overview)
    }
}

/** A port failure (a lock or a closed database) reads as unavailable, never as a crash on the page. */
internal fun <T> callPort(call: () -> T?): T? = try {
    call()
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    null
}

/** True when the port has an entry for [key]. Reads on the caller's IO dispatcher. */
internal suspend fun pluginRulesHasEntry(port: PluginRulesPort, key: PluginRuleEntryKey, nowMs: Long): Boolean =
    withContext(Dispatchers.IO) { callPort { port.overview(nowMs) }?.entries?.any { it.key == key } == true }

@Composable
internal fun rememberPluginRulesController(port: PluginRulesPort): PluginRulesController {
    val scope = rememberCoroutineScope()
    val controller = remember(port, scope) { PluginRulesController(port, scope) }
    val lifecycleOwner = LocalLifecycleOwner.current
    LaunchedEffect(controller) { controller.refresh() }
    DisposableEffect(controller, lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> controller.refresh()
                Lifecycle.Event.ON_STOP -> controller.clearLockRequired()
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }
    return controller
}

@Composable
internal fun rememberPluginRuleText(): PluginRuleText {
    val context = LocalContext.current
    val is24Hour = DateFormat.is24HourFormat(context)
    return remember(context, is24Hour) {
        PluginRuleText(
            copy = AndroidPluginRuleCopy(context),
            is24Hour = is24Hour,
            isolate = { BidiFormatter.getInstance().unicodeWrap(it) },
        )
    }
}

internal fun formatSetUpDate(context: Context, changedAtMs: Long): String =
    DateUtils.formatDateTime(context, changedAtMs, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH)

internal fun formatChangedAt(context: Context, changedAtMs: Long): String =
    DateUtils.formatDateTime(
        context,
        changedAtMs,
        DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_ABBREV_MONTH,
    )

/** Resolves catalog keys from the generated `peppy_*` string resources, so the builder needs no Compose. */
internal class AndroidPluginRuleCopy(private val context: Context) : PluginRuleCopy {
    override fun get(key: String): String = context.getString(ids.getValue(key))

    internal companion object {
        val ids: Map<String, Int> = mapOf(
            "plugin_rules_when_received" to R.string.peppy_plugin_rules_when_received,
            "plugin_rules_when_sent" to R.string.peppy_plugin_rules_when_sent,
            "plugin_rules_from" to R.string.peppy_plugin_rules_from,
            "plugin_rules_to" to R.string.peppy_plugin_rules_to,
            "plugin_rules_containing" to R.string.peppy_plugin_rules_containing,
            "plugin_rules_by" to R.string.peppy_plugin_rules_by,
            "plugin_rules_quoted" to R.string.peppy_plugin_rules_quoted,
            "plugin_rules_between" to R.string.peppy_plugin_rules_between,
            "plugin_rules_between_overnight" to R.string.peppy_plugin_rules_between_overnight,
            "plugin_rules_on_weekdays" to R.string.peppy_plugin_rules_on_weekdays,
            "plugin_rules_on_weekends" to R.string.peppy_plugin_rules_on_weekends,
            "plugin_rules_every_day_except" to R.string.peppy_plugin_rules_every_day_except,
            "plugin_rules_on_days" to R.string.peppy_plugin_rules_on_days,
            "plugin_rules_list_or" to R.string.peppy_plugin_rules_list_or,
            "plugin_rules_list_comma" to R.string.peppy_plugin_rules_list_comma,
            "plugin_rules_list_and" to R.string.peppy_plugin_rules_list_and,
            "plugin_rules_list_more_one" to R.string.peppy_plugin_rules_list_more_one,
            "plugin_rules_list_more_many" to R.string.peppy_plugin_rules_list_more_many,
            "plugin_rules_hold_note" to R.string.peppy_plugin_rules_hold_note,
            "plugin_rules_refuse_note" to R.string.peppy_plugin_rules_refuse_note,
            "plugin_rules_tell_note" to R.string.peppy_plugin_rules_tell_note,
            "plugin_rules_values_from" to R.string.peppy_plugin_rules_values_from,
            "plugin_rules_values_to" to R.string.peppy_plugin_rules_values_to,
            "plugin_rules_values_containing" to R.string.peppy_plugin_rules_values_containing,
            "plugin_rules_do_archive" to R.string.peppy_plugin_rules_do_archive,
            "plugin_rules_do_pin" to R.string.peppy_plugin_rules_do_pin,
            "plugin_rules_do_read" to R.string.peppy_plugin_rules_do_read,
            "plugin_rules_do_read_archive" to R.string.peppy_plugin_rules_do_read_archive,
            "plugin_rules_do_read_pin" to R.string.peppy_plugin_rules_do_read_pin,
            "plugin_rules_do_pin_archive" to R.string.peppy_plugin_rules_do_pin_archive,
            "plugin_rules_do_read_pin_archive" to R.string.peppy_plugin_rules_do_read_pin_archive,
            "plugin_rules_do_tell_only" to R.string.peppy_plugin_rules_do_tell_only,
            "plugin_rules_do_hold" to R.string.peppy_plugin_rules_do_hold,
            "plugin_rules_do_refuse" to R.string.peppy_plugin_rules_do_refuse,
            "plugin_rules_type_sms" to R.string.peppy_plugin_rules_type_sms,
            "plugin_rules_type_mms" to R.string.peppy_plugin_rules_type_mms,
            "plugin_rules_type_rcs" to R.string.peppy_plugin_rules_type_rcs,
            "plugin_rules_day_mon" to R.string.peppy_plugin_rules_day_mon,
            "plugin_rules_day_tue" to R.string.peppy_plugin_rules_day_tue,
            "plugin_rules_day_wed" to R.string.peppy_plugin_rules_day_wed,
            "plugin_rules_day_thu" to R.string.peppy_plugin_rules_day_thu,
            "plugin_rules_day_fri" to R.string.peppy_plugin_rules_day_fri,
            "plugin_rules_day_sat" to R.string.peppy_plugin_rules_day_sat,
            "plugin_rules_day_sun" to R.string.peppy_plugin_rules_day_sun,
            "plugin_rules_set_up_on" to R.string.peppy_plugin_rules_set_up_on,
            "plugin_rules_set_up_on_removed" to R.string.peppy_plugin_rules_set_up_on_removed,
            "plugin_rules_set_up_on_unknown" to R.string.peppy_plugin_rules_set_up_on_unknown,
            "plugin_rules_set_up_on_dated" to R.string.peppy_plugin_rules_set_up_on_dated,
            "devices_unnamed" to R.string.peppy_devices_unnamed,
        )
    }
}
