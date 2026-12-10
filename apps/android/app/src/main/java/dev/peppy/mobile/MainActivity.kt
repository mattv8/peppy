package dev.peppy.mobile

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource
import dev.peppy.mobile.account.AccountStatusNotifier
import dev.peppy.mobile.account.AccountTabRequests
import dev.peppy.mobile.account.AndroidHostedSecureStore
import dev.peppy.mobile.account.HostedAccountClient
import dev.peppy.mobile.account.HostedFailure
import dev.peppy.mobile.contacts.ContactSyncHost
import dev.peppy.mobile.gateway.GatewayStatus
import dev.peppy.mobile.gateway.ImportResult
import dev.peppy.mobile.gateway.RecoveryReason
import dev.peppy.mobile.gateway.SyncPhase
import dev.peppy.mobile.gateway.UnlockResult
import dev.peppy.mobile.pluginrules.PluginRulesNotifier
import dev.peppy.mobile.pluginrules.PluginRulesOpenRequests
import dev.peppy.mobile.pluginrules.pluginRulesEntryFromTap
import dev.peppy.mobile.sms.SmsCaptureLifecycle
import dev.peppy.mobile.ui.theme.PeppyTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val hostedAccountClient by lazy { HostedAccountClient(AndroidHostedSecureStore(applicationContext)) }
    private val hostedRenewalScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var foregroundUserInteractionEnabled = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val systemBars = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = systemBars, navigationBarStyle = systemBars)
        setContent { PeppyTheme { Surface { CompanionScreen(this@MainActivity) } } }
        if (savedInstanceState == null) requestAccountTabIfNotified(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        requestAccountTabIfNotified(intent)
    }

    private fun requestAccountTabIfNotified(intent: Intent?) {
        if (intent?.getBooleanExtra(AccountStatusNotifier.EXTRA_OPEN_ACCOUNT, false) == true) AccountTabRequests.request()
        val pluginRulesEntry = pluginRulesEntryFromTap(
            intent?.component?.className,
            intent?.getStringExtra(PluginRulesNotifier.EXTRA_OPEN_PLUGIN_RULES),
        )
        if (pluginRulesEntry != null) {
            PluginRulesOpenRequests.request(pluginRulesEntry)
            AccountTabRequests.request()
        }
    }

    override fun onResume() {
        super.onResume()
        foregroundUserInteractionEnabled = true
        // A challenge can expire while the process remains alive; foreground re-enters the
        // serialized relay reconciliation path without doing network work on the activity.
        RelayWakeRuntime.enrollmentChanged(applicationContext)
        SmsCaptureLifecycle.onPermissionOrForeground(applicationContext)
        ContactSyncHost.onPermissionOrForeground(applicationContext)
    }

    override fun onPause() {
        foregroundUserInteractionEnabled = false
        super.onPause()
    }

    override fun onUserInteraction() {
        super.onUserInteraction()
        if (!foregroundUserInteractionEnabled) return
        hostedRenewalScope.launch {
            try {
                hostedAccountClient.renewAfterUserInteraction()
            } catch (_: Exception) {
                // Renewal is silent. A later user interaction retries transient failures.
            }
        }
    }

    override fun onDestroy() {
        hostedRenewalScope.cancel()
        super.onDestroy()
    }
}

internal val SMS_PERMISSIONS = arrayOf(Manifest.permission.RECEIVE_SMS, Manifest.permission.SEND_SMS, Manifest.permission.READ_SMS)
internal val MMS_PERMISSIONS = arrayOf(Manifest.permission.READ_SMS, Manifest.permission.RECEIVE_MMS)

internal fun granted(context: Context, permission: String) =
    context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

internal fun importMessage(result: ImportResult): String = when (result) {
    ImportResult.IMPORTED -> "Credential verified for this phone. Unlock with the vault passphrase next."
    ImportResult.UPDATED -> "Credential refreshed for the same device. Local data and its protected key were kept."
    ImportResult.INVALID_CREDENTIAL -> "This file is not a valid Peppy v1 device credential (16 KiB maximum)."
    ImportResult.SERVER_REJECTED -> "The server did not accept this credential for its vault and device."
    ImportResult.SETUP_TOKEN_REJECTED -> "The setup code is incorrect. Check the code configured with PEPPY_SETUP_TOKEN and try again."
    ImportResult.SETUP_WINDOW_CLOSED -> "Setup window closed. Restart the server to continue setup."
    ImportResult.INSTANCE_ALREADY_CLAIMED -> "This server has already been set up. Connect with your admin password or vault shared secret instead."
    ImportResult.NOT_A_GATEWAY -> "This credential belongs to a viewing device. Pair this phone to send SMS instead."
    ImportResult.NETWORK_ERROR -> "Could not reach the Peppy server. Check the connection and try again."
    ImportResult.IDENTITY_MISMATCH -> "This phone is already bound to a different server, vault, or device. Import refused to protect existing data."
    ImportResult.EXISTING_DATA_WITHOUT_KEY -> "Local Peppy data exists without its protected key. Import refused so that data is not overwritten."
    ImportResult.STORAGE_ERROR -> "Secure storage on this phone is unavailable. Nothing was saved."
}

internal fun enrollmentErrorMessage(code: String?): Int? = when (code) {
    "admin_required" -> R.string.peppy_enrollment_error_admin_required
    "foreign_vault" -> R.string.peppy_enrollment_error_foreign_vault
    "vault_owner_required" -> R.string.peppy_enrollment_error_vault_owner_required
    "request_not_approved" -> R.string.peppy_enrollment_error_request_not_approved
    "username_taken" -> R.string.peppy_enrollment_error_username_taken
    "operation_conflict" -> R.string.peppy_enrollment_error_operation_conflict
    "invite_invalid" -> R.string.peppy_enrollment_error_invite_invalid
    "request_not_found" -> R.string.peppy_enrollment_error_request_not_found
    "vault_not_found" -> R.string.peppy_enrollment_error_vault_not_found
    "invalid_username" -> R.string.peppy_enrollment_error_invalid_username
    "invalid_display_name" -> R.string.peppy_enrollment_error_invalid_display_name
    "vault_request_limited" -> R.string.peppy_enrollment_error_vault_request_limited
    "create_vault_limited" -> R.string.peppy_enrollment_error_create_vault_limited
    "manual_owner_limited" -> R.string.peppy_enrollment_error_manual_owner_limited
    else -> null
}

internal fun unlockMessage(result: UnlockResult): String = when (result) {
    UnlockResult.UNLOCKED -> "Vault keys unlocked. Background sync is enabled."
    UnlockResult.NOT_ENROLLED -> "Import a device credential first."
    UnlockResult.DATABASE_UNAVAILABLE -> "The local encrypted database could not be opened with this phone's protected key."
    UnlockResult.WRONG_PASSPHRASE -> "That passphrase does not match this vault."
    UnlockResult.SUPERSEDED -> "The credential changed while unlocking. Enter the passphrase again."
    UnlockResult.FAILED -> "Unlock failed. Try again."
}

@Composable
internal fun syncMessage(status: GatewayStatus): String = when {
    status.syncPhase == SyncPhase.RECOVERY_REQUIRED -> when (status.recoveryReason) {
        RecoveryReason.PRODUCER_CONFLICT -> "Sync stopped. This phone's updates conflict with an earlier install. Set it up again as a new device."
        RecoveryReason.DATABASE_MISSING -> "Sync stopped. This phone's message storage is missing, so nothing will be sent. Set it up again as a new device."
        else -> "Sync stopped. This phone's sign-in was already used by an earlier install. Set it up again as a new device."
    }
    status.outboxRejection != null -> "Sync stopped. The server refused an update (${status.outboxRejection}). Sending and uploads are paused. Set this phone up again."
    status.softRejection != null -> "Server error (${status.softRejection.code}). Trying again automatically" +
        (System.currentTimeMillis() - status.softRejection.firstSeenMs).let { ageMs ->
            if (ageMs < 3_600_000L) "." else " (since ~${(ageMs + 1_800_000L) / 3_600_000L} h)."
        }
    !status.sharedKeysReady -> stringResource(R.string.peppy_not_unlocked)
    status.syncPhase == SyncPhase.LIVE -> stringResource(R.string.peppy_toggle_android_sync_ready)
    else -> stringResource(R.string.peppy_toggle_android_sync_setup_body)
}

internal data class SubscriptionSelection(
    val accountId: String? = null,
    val enrolledVaultId: String? = null,
    val revision: Int = 0,
)

internal enum class SubscriptionRouteFeedback { STORAGE, SIGN_IN }

internal data class SubscriptionRouteState(
    val selection: SubscriptionSelection = SubscriptionSelection(),
    val feedback: SubscriptionRouteFeedback? = null,
)

internal suspend fun loadSubscriptionRoute(
    current: SubscriptionRouteState,
    readAccountId: suspend () -> String?,
    readVaultId: suspend () -> String?,
): SubscriptionRouteState = try {
    val accountId = try {
        readAccountId()
    } catch (failure: HostedFailure) {
        if (failure.kind == HostedFailure.Kind.SESSION_EXPIRED) null else throw failure
    }
    current.copy(
        selection = SubscriptionSelection(accountId, readVaultId(), current.selection.revision),
        feedback = null,
    )
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    current.copy(feedback = SubscriptionRouteFeedback.STORAGE)
}

internal suspend fun signInSubscriptionRoute(
    current: SubscriptionRouteState,
    signIn: suspend () -> String?,
    readVaultId: suspend () -> String?,
): SubscriptionRouteState = try {
    val accountId = signIn() ?: return current.copy(feedback = null)
    current.copy(
        selection = SubscriptionSelection(accountId, readVaultId(), current.selection.revision + 1),
        feedback = null,
    )
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    current.copy(feedback = SubscriptionRouteFeedback.SIGN_IN)
}
