package dev.peppy.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.SystemClock
import androidx.core.content.ContextCompat
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import dev.peppy.mobile.account.AccountAccessState
import dev.peppy.mobile.account.isAccountPolicyDenial
import dev.peppy.mobile.attachments.AttachmentRetentionDriver
import dev.peppy.mobile.contacts.ContactPhotoTransfer
import dev.peppy.mobile.contacts.ContactSyncHost
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.gateway.GatewayHttp
import dev.peppy.mobile.gateway.PassRevokedRoster
import dev.peppy.mobile.gateway.RevokedRoster
import dev.peppy.mobile.gateway.loadRevokedRoster
import dev.peppy.mobile.gateway.retireRevokedForDispatch
import dev.peppy.mobile.gateway.retireRevokedWriters
import dev.peppy.mobile.gateway.GatewayPolicyHost
import dev.peppy.mobile.gateway.GatewayStateStore
import dev.peppy.mobile.gateway.GatewayTransportException
import dev.peppy.mobile.gateway.HistoryTooLargeKind
import dev.peppy.mobile.gateway.HttpResult
import dev.peppy.mobile.gateway.MessageHistoryRequestCoordinator
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.gateway.RecoveryReason
import dev.peppy.mobile.gateway.ServerReachabilityState
import dev.peppy.mobile.gateway.SyncPhase
import dev.peppy.mobile.messagingapp.MessagingAppSync
import dev.peppy.mobile.pluginrules.PluginRulesNotifier
import dev.peppy.mobile.pluginrules.toPluginRulesNotice
import dev.peppy.mobile.mms.AndroidMmsCarrier
import dev.peppy.mobile.mms.MMS_ACCOUNT_PAUSED_REASON
import dev.peppy.mobile.mms.MmsDispatcher
import dev.peppy.mobile.mms.MmsLimits
import dev.peppy.mobile.mms.MmsMediaTransfer
import dev.peppy.mobile.mms.MmsPreferences
import dev.peppy.mobile.mms.MmsRemoteQuota
import dev.peppy.mobile.mms.MmsTransferHealth
import dev.peppy.mobile.mms.MmsTransferResult
import dev.peppy.mobile.mms.mmsReceiveGranted
import dev.peppy.mobile.sms.AndroidSmsCarrier
import dev.peppy.mobile.sms.DispatchSummary
import dev.peppy.mobile.sms.SmsCallbackReconciler
import dev.peppy.mobile.sms.SmsCallbackStore
import dev.peppy.mobile.sms.SmsDispatcher
import dev.peppy.mobile.sms.smsReadGranted
import dev.peppy.mobile.telephony.SimRoutes
import java.io.IOException
import java.util.TimeZone
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativePhoneRulesNotice
import uniffi.peppy_mobile_bindings.NativePhoneRulesReport
import uniffi.peppy_mobile_bindings.NativeIngestState
import uniffi.peppy_mobile_bindings.NativeRawSnapshotRecord
import uniffi.peppy_mobile_bindings.NativeSnapshotManifestEntry
import uniffi.peppy_mobile_bindings.NativeSnapshotProgress
import uniffi.peppy_mobile_bindings.NativeSnapshotPurpose

enum class GatewayEnqueueCause(val code: Long) {
    SOCKET_READY(1),
    SOCKET_EVENT(2),
    SOCKET_RESYNC(3),
    RELAY_WAKE(4),
    NOTIFICATION_LISTENER(5),
    NOTIFICATION_RECONCILE(6),
    SMS_RECEIVER(7),
    SMS_CAPTURE(8),
    MMS_CAPTURE(9),
    HISTORY_CONTROL(10),
    WORKER_CONTINUATION(11),
    REACHABILITY(12),
    UNLOCK(13),
    SETTINGS(14),
    ENROLLMENT(15),
    RCS_LINK(16),
    RCS_RECEIVE(17),
    RCS_MEDIA(18),
    RCS_SEND(19),
    RCS_REFUSAL(20),
    CONTACT_SYNC(21),
    MMS_CALLBACK(22),
    BOOT(23),
    FOREGROUND(24),
    NOTIFICATION_REMOVED(25),
    RCS_REACTION_CAPABILITY(26),
    RCS_REACTION_RECEIVE(27),
    RCS_GROUP_MEMBER_CAPABILITY(28),
    RCS_GROUP_MEMBER_RESULT(29),
}

object GatewayWork {
    const val NAME = "peppy-gateway-sync"
    const val PERIODIC_NAME = "peppy-gateway-periodic"

    private fun constraints() = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

    private const val COALESCE = "peppy-gateway-sync-coalesce"
    private const val DIRTY = "dirty.v1"
    private const val CAPTURE_HINT_PENDING = "capture-hint-pending.v1"
    private val coalescer = GatewaySyncCoalescer()

    /** Unique, network-constrained work; hints set a durable dirty bit while a pass is running. */
    fun enqueue(context: Context, cause: GatewayEnqueueCause, diagnosticParent: Long = 0L) {
        request(context, cause, urgent = false, diagnosticParent = diagnosticParent, captureHint = true)
    }

    /** Wake hints are latency-sensitive, but quota exhaustion must still retain bounded sync work. */
    fun enqueueUrgent(context: Context, cause: GatewayEnqueueCause) {
        request(context, cause, urgent = true, diagnosticParent = 0L, captureHint = true)
    }

    /** Schedules an upload after capture without requesting another capture pass. */
    internal fun enqueueAfterCapture(context: Context, cause: GatewayEnqueueCause, diagnosticParent: Long = 0L) {
        request(context, cause, urgent = false, diagnosticParent = diagnosticParent, captureHint = false)
    }

    private fun request(context: Context, cause: GatewayEnqueueCause, urgent: Boolean, diagnosticParent: Long, captureHint: Boolean) {
        val diagnosticsEnabled = SyncDiagnostics.enabled
        val enqueuedMs = if (diagnosticsEnabled) SyncDiagnostics.nowMs() else 0L
        val requestTrace = if (diagnosticsEnabled) SyncDiagnostics.currentTraceId() else 0L
        val appendToActivePass = coalescer.request()
        if (diagnosticsEnabled) {
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.PARENT_ID to diagnosticParent, SyncTraceField.TRACE_ID to requestTrace, SyncTraceField.ENQUEUED_MS to enqueuedMs, SyncTraceField.SOURCE to if (appendToActivePass) 1 else 0, SyncTraceField.REASON to cause.code)
        }
        context.getSharedPreferences(COALESCE, 0).edit().putBoolean(DIRTY, true).apply {
            if (captureHint) putBoolean(CAPTURE_HINT_PENDING, true)
        }.commit()
        WorkManager.getInstance(context).enqueueUniqueWork(
            NAME,
            if (appendToActivePass) ExistingWorkPolicy.APPEND_OR_REPLACE else ExistingWorkPolicy.KEEP,
            createRequest(urgent, diagnosticParent, enqueuedMs, requestTrace, if (diagnosticsEnabled) SyncDiagnostics.currentSessionToken() else 0L),
        )
    }

    internal fun createRequest(urgent: Boolean, diagnosticParent: Long = 0L, enqueuedMs: Long = 0L, requestTrace: Long = 0L, session: Long = 0L, apiLevel: Int = Build.VERSION.SDK_INT) =
        OneTimeWorkRequestBuilder<GatewaySyncWorker>()
            .setConstraints(constraints())
            // Pre-S emulates expedited work with a foreground service. This bounded worker
            // remains ordinary there instead of claiming a foreground notification state.
            .apply {
                if (urgent && apiLevel >= Build.VERSION_CODES.S) {
                    setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                }
            }
            .apply {
                if (SyncDiagnostics.enabled) setInputData(
                    Data.Builder().putLong(DIAGNOSTIC_PARENT, diagnosticParent).putLong(DIAGNOSTIC_ENQUEUED_MS, enqueuedMs).putLong(DIAGNOSTIC_SESSION, session)
                        .putLong(DIAGNOSTIC_REQUEST_TRACE, requestTrace).build(),
                )
            }
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
            .build()

    internal const val DIAGNOSTIC_PARENT = "peppy-gateway-diagnostic-parent"
    internal const val DIAGNOSTIC_ENQUEUED_MS = "peppy-gateway-diagnostic-enqueued-ms"
    internal const val DIAGNOSTIC_REQUEST_TRACE = "peppy-gateway-diagnostic-request-trace"
    internal const val DIAGNOSTIC_SESSION = "peppy-gateway-diagnostic-session"

    /** Called only under [GatewaySyncWorker]'s process-wide pass mutex; a missing hint conservatively requests capture. */
    internal fun beginPass(context: Context): Boolean {
        coalescer.begin()
        val prefs = context.getSharedPreferences(COALESCE, 0)
        val captureHint = prefs.getBoolean(CAPTURE_HINT_PENDING, true)
        prefs.edit().putBoolean(DIRTY, false).putBoolean(CAPTURE_HINT_PENDING, false).commit()
        return captureHint
    }

    /** Records a capture follow-up requested by an ordinary or urgent gateway wake. */
    internal fun captureHintPending(context: Context) {
        context.getSharedPreferences(COALESCE, 0).edit().putBoolean(CAPTURE_HINT_PENDING, true).commit()
    }

    internal fun restoreCaptureHint(context: Context) = captureHintPending(context)

    internal fun shouldEnqueueSmsCapture(captureHint: Boolean, readGranted: Boolean) = captureHint && readGranted

    internal fun shouldEnqueueMmsCapture(captureHint: Boolean, enabled: Boolean, receiveGranted: Boolean) =
        captureHint && enabled && receiveGranted

    /** Core admission is queried only after the normal receive/apply pass has made requests durable. */
    internal fun publishAndScheduleMessageHistory(
        client: NativeClientInterface,
        generation: String,
        smsAvailable: Boolean,
        mmsAvailable: Boolean,
        permission: Boolean,
        policy: Boolean,
        smsCaptureAllowed: Boolean,
        mmsCaptureAllowed: Boolean,
        deferMmsUnavailable: Boolean = false,
        enqueueSms: () -> Unit,
        enqueueMms: () -> Unit,
        smsPermissionGranted: Boolean = permission,
        mmsPermissionGranted: Boolean = permission,
    ): Boolean {
        var controlPublished = false
        val history = MessageHistoryRequestCoordinator(client) { controlPublished = true }
        runCatching { history.publish(generation, smsAvailable, mmsAvailable, permission, policy) }
        runCatching {
            if (history.drain(generation) > 0) controlPublished = true
        }
        val readiness = runCatching { history.pending(generation) }.getOrNull() ?: return controlPublished
        if (readiness.needsSms) {
            if (smsCaptureAllowed) enqueueSms()
            else settleUnavailableHistory(history, generation, "sms", smsPermissionGranted)
        }
        if (readiness.needsMms) {
            if (mmsCaptureAllowed) enqueueMms()
            else if (!deferMmsUnavailable) settleUnavailableHistory(history, generation, "mms", mmsPermissionGranted)
        }
        return controlPublished
    }

    private fun settleUnavailableHistory(
        history: MessageHistoryRequestCoordinator,
        generation: String,
        transport: String,
        permissionGranted: Boolean,
    ) {
        runCatching {
            history.begin(generation, transport)?.let { admission ->
                history.finish(
                    generation,
                    admission,
                    observations = 0,
                    exhausted = false,
                    reason = if (permissionGranted) "policy_denied" else "permission_denied",
                )
            }
        }
    }

    /** Preserves the finishing fence so a concurrent wake appends one bounded successor. */
    internal fun finishPass() {
        coalescer.finish()
    }

    /**
     * Commands queued on other devices have no push wake in this checkpoint, so a 15-minute
     * (platform minimum) network-constrained periodic pass picks them up; Doze may defer it.
     */
    fun ensurePeriodic(context: Context) {
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            PERIODIC_NAME,
            ExistingPeriodicWorkPolicy.KEEP,
            PeriodicWorkRequestBuilder<GatewaySyncWorker>(15, TimeUnit.MINUTES)
                .setConstraints(constraints())
                .build(),
        )
    }
}

/** In-process companion to the durable dirty bit; it proves one active pass gets one successor. */
internal class GatewaySyncCoalescer {
    private var running = false
    private var successorQueued = false

    /** True means this request must append exactly one successor to the current unique chain. */
    @Synchronized fun request(): Boolean {
        if (!running || successorQueued) return false
        successorQueued = true
        return true
    }

    @Synchronized fun begin() {
        running = true
        successorQueued = false
    }

    /** Keep the finishing fence until the next pass begins, closing WorkManager's success race. */
    @Synchronized fun finish() {
        // A request after this point still appends to this pass rather than being swallowed by KEEP.
    }
}

/** Keep disabled policy from ever reaching a new carrier permit. Existing callback recovery bypasses this gate. */
internal object GatewayDispatchPolicy {
    fun sms(policyAllowsCapture: Boolean, dispatch: () -> DispatchSummary): DispatchSummary =
        if (policyAllowsCapture) dispatch() else DispatchSummary(0, 0, 0, false)
}

internal class CarrierDispatchPass {
    val proofBlocked = mutableSetOf<String>()
    private var proofBlockedCount = 0

    fun dispatch(mmsDispatch: () -> DispatchSummary, smsDispatch: (Int) -> DispatchSummary): DispatchSummary {
        val mms = mmsDispatch()
        mms.proofBlockedCommandIds.forEach { if (it !in proofBlocked) proofBlocked.add(it) }
        proofBlockedCount += mms.carrierOnlyProofBlocked
        val sms = smsDispatch((SmsDispatcher.MAX_COMMANDS_PER_RUN - mms.submitted - mms.refusedBeforeCarrier).coerceAtLeast(0))
        sms.proofBlockedCommandIds.forEach { if (it !in proofBlocked) proofBlocked.add(it) }
        proofBlockedCount += sms.carrierOnlyProofBlocked
        return DispatchSummary(mms.submitted + sms.submitted, mms.refusedBeforeCarrier + sms.refusedBeforeCarrier,
            mms.waiting + sms.waiting, mms.moreRemaining || sms.moreRemaining,
            mms.carrierOnlyProofBlocked + sms.carrierOnlyProofBlocked, mms.proofBlockedCommandIds + sms.proofBlockedCommandIds)
    }

    fun notifyWakes(commandsProgressed: Boolean) {
        if (proofBlocked.isNotEmpty()) RcsSendWake.notifyProofBlocked(proofBlocked)
        if (commandsProgressed || proofBlockedCount > 0 || proofBlocked.isNotEmpty()) RcsSendWake.notifyCommandsJournaled(commandsProgressed)
    }
}

/** Server rejected the credential; retrying cannot help until the user re-imports. */
class GatewayAuthException : IOException("credential rejected")

/**
 * A coded `operation_not_permitted` 403: the account is read-only. It pauses the phase that hit it
 * for this pass. It is never an auth failure, an outbox rejection, or a soft rejection.
 */
internal class GatewayAccountPausedException : IOException("account access paused")
internal class StaleGatewaySessionException : IllegalStateException("gateway session retired")

/**
 * One bounded sync pass over authenticated HTTP. Phases are isolated: a receive or snapshot failure
 * does not prevent uploading captures, and vice versa; the first transient failure is reported so
 * the worker retries with backoff.
 *
 * Bootstrap: a fresh database never starts live replay at cursor 0 (which would deliver historical
 * commands as live). It stages the server snapshot first (the core imports those commands as
 * historical, so they can never obtain a carrier permit). Any snapshot record produced by this
 * device ID proves the credential was used by an earlier install: the gateway enters the durable
 * RECOVERY_REQUIRED state, sets the core restore guard, and never uploads or touches the carrier.
 * Nothing is uploaded and no command is executed until the bootstrap snapshot is fully drained.
 *
 * Budgets per pass: snapshot staging and snapshot draining each have a 20-second time budget; live
 * replay has up to 4 pages (200 events) and 4 apply batches of 50; uploads have up to 50 entries
 * before and after dispatch, and carrier dispatch handles at most 10 commands.
 */
class GatewaySync(
    private val client: NativeClientInterface,
    private val http: GatewayHttp,
    private val state: GatewayStateStore,
    private val deviceId: String,
    private val dispatch: () -> DispatchSummary,
    private val capabilities: JSONObject,
    private val media: () -> MmsTransferResult = { MmsTransferResult(false, 0, 0, emptyList()) },
    /** Owner contact pass (capture, scan, permitted OS writes); true when bounded work remains. */
    private val contacts: () -> Boolean = { false },
    /** Contact photo reference registration/reclaim; must precede outbox upload. */
    private val contactPhotos: () -> Boolean = { false },
    /** Android-only bounded cleanup after finalized outbox work. */
    private val cleanupMmsCiphertext: () -> Unit = {},
    /** Bounded archive/blocklist reconciliation with the companion messaging app. */
    private val messagingApp: () -> Unit = {},
    /** Phone rules pass (message rules, send settlement, notices); true only when it changed something and more remains. */
    private val phoneRules: () -> Boolean = { false },
    /** Fences transport completions from a vault/device binding replaced while the pass was active. */
    private val sessionCurrent: () -> Boolean = { true },
    /** Atomically validates the session and applies a short preference-only commit. */
    private val commitSessionState: (() -> Unit) -> Boolean = { commit -> commit(); true },
    /** Reconciles durable cancellation requests after receive/apply and before effects. */
    private val processPendingSendCancellations: () -> Boolean = { client.processPendingSendCancellations() },
    /** Publishes this phone's dismissal availability; the production caller supplies the OS facts. */
    private val publishNotificationDismissalStatus: () -> Unit = {},
    /** Applies core-owned dismissals through the notification listener, which may be disconnected. */
    private val notificationDismissals: () -> Unit = { NotificationMirrorService.runPendingDismissals() },
    /**
     * Retires commands a snapshot swallowed as history, at most one core batch per LIVE pass before
     * dispatch. Returns true while the core reports more to retire, so the pass asks for another pass.
     */
    private val retireSwallowedCommands: () -> Boolean = {
        client.retireSwallowedCommands()
        client.swallowedRetirementMoreRemains()
    },
    /** Cancellation fences phases before they admit new permits or invoke host effects. */
    private val effectPermitted: () -> Boolean = { true },
    private val nowMs: () -> Long = { System.currentTimeMillis() },
    /** Monotonic clock for snapshot pass budgets. */
    private val elapsedMs: () -> Long = { SystemClock.elapsedRealtime() },
) {
    private enum class GatewayPhase(val code: Long) {
        RECOVERY_WITHDRAW(1), CAPABILITIES(2), COMPACTION_CAPABILITY(3), BOOTSTRAP(4), BOOTSTRAP_DRAIN(5), DRAIN_BEFORE_RECEIVE(6), RECEIVE(7), DRAIN_AFTER_RECEIVE(8), SEND_CANCELLATIONS(23), RETIRE_SWALLOWED(24), CONTACT_REPAIR(9), NOTIFICATION_RECONCILE(10), NOTIFICATION_DISMISSAL_STATUS(26), NOTIFICATION_DISMISSALS(11), NOTIFICATION_MARK_READS(25), NOTIFICATION_PHONE_READS(21), NOTIFICATION_TEST_DISMISSALS(12), CONTACTS(13), MEDIA(14), CONTACT_PHOTOS(15), UPLOAD(16), DISPATCH(17), FINAL_CONTACT_PHOTOS(18), FINAL_UPLOAD(19), MMS_CLEANUP(BackgroundDiagnostics.MMS_CLEANUP_PHASE), MESSAGING_APP(22), PHONE_RULES(BackgroundDiagnostics.PHONE_RULES_PHASE),
    }
    class PassResult(
        val more: Boolean,
        val failure: Exception?,
        val producersReady: Boolean,
        val accountPaused: Boolean = false,
        val commandsProgressed: Boolean = false,
        val carrierOnlyProofBlocked: Int = 0,
        /** Received, applied, drained or uploaded something. Counted only while diagnostics are enabled. */
        val progress: Boolean = false,
        val proofBlockedCommandIds: Set<String> = emptySet(),
    )

    private var more = false
    private var failure: Exception? = null
    private var snapshotForRepair: JSONObject? = null
    private val diagnosticsEnabled = SyncDiagnostics.enabled
    private var received = 0L
    private var snapshotReceived = 0L
    private var progressed = 0L
    private var uploaded = 0L
    /** Media uploads and downloads of this pass; diagnostics-only, like the counters above. */
    private var mediaTransferred = 0L
    /** Set by a soft rejection so the second upload phase of the same pass does not POST again. */
    private var uploadSoftRejected = false
    private var snapshotRemaining = 0L
    private var contactReadiness: BackgroundDiagnostics.GatewayReadiness? = null
    private var retentionAllowsProducers = false
    private var accountPaused = false
    private var commandsProgressed = false
    private var carrierOnlyProofBlocked = 0
    private val proofBlockedCommandIds = mutableSetOf<String>()

    /** Setup progress commits at most once per [SETUP_PROGRESS_WRITE_MS]; [SetupProgressWriter.flush] keeps the last value. */
    private val setupWriter = SetupProgressWriter()

    private inner class SetupProgressWriter {
        private var pending: GatewayStateStore.SetupProgressState? = null
        private var lastWriteMs: Long? = null

        fun offer(progress: GatewayStateStore.SetupProgressState) {
            val now = elapsedMs()
            val last = lastWriteMs
            if (last == null || now - last >= SETUP_PROGRESS_WRITE_MS) write(progress, now) else pending = progress
        }

        fun flush() {
            pending?.let { write(it, elapsedMs()) }
        }

        private fun write(progress: GatewayStateStore.SetupProgressState, now: Long) {
            pending = null
            lastWriteMs = now
            commitState { state.writeSetupProgress(progress) }
        }
    }

    fun run(): PassResult {
        ensureEffectsPermitted()
        if (state.phase == SyncPhase.RECOVERY_REQUIRED) {
            // Withdraw routes so the desktop stops offering this gateway; nothing else.
            phase(GatewayPhase.RECOVERY_WITHDRAW) { publish(SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false)); false }
            return PassResult(false, failure, false, accountPaused)
        }
        if (!runAttachmentRetention()) return PassResult(false, null, false)
        ensureEffectsPermitted()
        phase(GatewayPhase.CAPABILITIES) {
            publish(capabilitiesForPhase())
            false
        }
        // Probe even when live replay does not need a resync; unknown/failed capability is false.
        phase(GatewayPhase.COMPACTION_CAPABILITY) { probeSnapshotCapability(); false }
        when (state.phase) {
            SyncPhase.BOOTSTRAP -> phase(GatewayPhase.BOOTSTRAP) { bootstrap() }
            SyncPhase.BOOTSTRAP_DRAINING -> phase(GatewayPhase.BOOTSTRAP_DRAIN) { finishBootstrap() }
            SyncPhase.LIVE -> {
                // Contact repair must not disable legacy SMS/MMS. Receive live commands first:
                // importing an unread command only through a snapshot would make it historical.
                phase(GatewayPhase.DRAIN_BEFORE_RECEIVE) { drain() }
                val continuingSnapshot = client.snapshotProgress() != null
                phase(GatewayPhase.RECEIVE) { receive() }
                var applyRemaining = true
                phase(GatewayPhase.DRAIN_AFTER_RECEIVE) { applyRemaining = drain(); applyRemaining }
                phase(GatewayPhase.SEND_CANCELLATIONS) { processPendingSendCancellations() }
                // Core refuses while a snapshot stages or drains; a failure is recorded as a phase
                // failure and does not stop the dispatch phase below.
                phase(GatewayPhase.RETIRE_SWALLOWED) { retireSwallowedCommands() }
                if (!continuingSnapshot && !applyRemaining && client.contactRepairRequired() && client.serverCompactionSupported()) {
                    phase(GatewayPhase.CONTACT_REPAIR) { repairContactProjection() }
                }
                phase(GatewayPhase.NOTIFICATION_RECONCILE) { NotificationMirrorService.reconcile(); false }
                // Publishes before dismissals, so a computer sees this phone's block before any
                // dismissal it sent is applied. It needs no listener connection.
                phase(GatewayPhase.NOTIFICATION_DISMISSAL_STATUS) { publishNotificationDismissalStatus(); false }
                // Receive/apply precedes any OS effect and outbound upload. A disconnected listener
                // or revoked access leaves the durable core effect pending rather than completing it.
                phase(GatewayPhase.NOTIFICATION_DISMISSALS) { notificationDismissals(); false }
                // Mark-read follows dismissals and precedes phone reads; both are core-owned effects.
                phase(GatewayPhase.NOTIFICATION_MARK_READS) { NotificationMirrorService.runPendingMarkReads(); false }
                phase(GatewayPhase.NOTIFICATION_PHONE_READS) { NotificationMirrorService.runPhoneReads(); false }
                // Synthetic records are core-only, so retire them without listener access.
                phase(GatewayPhase.NOTIFICATION_TEST_DISMISSALS) { NotificationTestCapture.applyDismissals(client); false }
                // Drain newly queued retention uses (such as pending_send from received media
                // commands or releases from cancellations/retirements) before producer, media,
                // and dispatch phases check retention.
                ensureEffectsPermitted()
                if (!runAttachmentRetention(onlyIfPending = true)) return PassResult(false, null, false)
                // Contacts follow receive/apply so incoming edits are journaled first.
                // The contact-photo phase scans the outbox backlog and waits for accepted uploads.
                if (mayEmit() && retentionAllowsProducers && !client.contactRepairRequired()) phase(GatewayPhase.CONTACTS) { contacts() }
                // Media is local encrypted work, but it must finish before its message envelope is
                // uploaded or a carrier command which references it can be dispatched.
                if (mayEmit()) phase(GatewayPhase.MEDIA) { transferMedia() }
                // Photo references are registered before the core releases those envelopes.
                if (mayPrepare() && retentionAllowsProducers) phase(GatewayPhase.CONTACT_PHOTOS) { contactPhotos() }
            }
            SyncPhase.RECOVERY_REQUIRED -> Unit
        }
        if (mayEmit()) phase(GatewayPhase.MESSAGING_APP) { messagingApp(); false }
        if (mayEmit()) optionalPhase(GatewayPhase.PHONE_RULES) { phoneRules() }
        if (mayEmit()) phase(GatewayPhase.UPLOAD) { upload() }
        if (mayEmit()) phase(GatewayPhase.DISPATCH) {
            dispatch().also { carrierOnlyProofBlocked += it.carrierOnlyProofBlocked; proofBlockedCommandIds.addAll(it.proofBlockedCommandIds) }.moreRemaining
        }
        // Envelopes sealed during the first upload may have produced new photo registrations.
        if (mayPrepare() && retentionAllowsProducers && state.phase == SyncPhase.LIVE) phase(GatewayPhase.FINAL_CONTACT_PHOTOS) { contactPhotos() }
        if (mayEmit()) phase(GatewayPhase.FINAL_UPLOAD) { upload() }
        if (mayEmit()) phase(GatewayPhase.MMS_CLEANUP) { cleanupMmsCiphertext(); false }
        if (diagnosticsEnabled) BackgroundDiagnostics.gateway(received, snapshotReceived, progressed, uploaded, snapshotRemaining, contactReadiness)
        val progress = diagnosticsEnabled && (received > 0L || snapshotReceived > 0L || progressed > 0L || uploaded > 0L || mediaTransferred > 0L)
        return PassResult(more, failure, retentionAllowsProducers, accountPaused, commandsProgressed, carrierOnlyProofBlocked, progress, proofBlockedCommandIds)
    }

    private fun mayEmit() = state.phase == SyncPhase.LIVE && state.outboxRejection == null
    private fun mayPrepare() = mayEmit() && state.softRejection == null

    /**
     * Runs the core-owned retention driver. Returns `false` only when the gateway session became
     * stale mid-flight so the caller can abort the obsolete pass immediately.
     */
    private fun runAttachmentRetention(onlyIfPending: Boolean = false): Boolean {
        try {
            if (onlyIfPending && (!retentionAllowsProducers || !client.attachmentRetentionProtocolEnabled() || !client.attachmentRetentionPreparationPending())) {
                return true
            }
            http.setAttachmentProducerReady(false)
            val retention = AttachmentRetentionDriver(client, http) { sessionCurrent() && effectPermitted() }
            when (retention.run()) {
                AttachmentRetentionDriver.Outcome.STALE -> {
                    ensureEffectsPermitted()
                    return false
                }
                AttachmentRetentionDriver.Outcome.DEFERRED -> {
                    retentionAllowsProducers = false
                    if (retention.accountPaused) accountPaused = true
                    else if (failure == null) failure = GatewayTransportException("retention negotiation deferred")
                }
                AttachmentRetentionDriver.Outcome.MORE -> {
                    retentionAllowsProducers = false
                    more = true
                }
                AttachmentRetentionDriver.Outcome.DRAINED, AttachmentRetentionDriver.Outcome.LEGACY -> {
                    retentionAllowsProducers = true
                    http.setAttachmentProducerReady(true)
                }
            }
        } catch (error: GatewayAuthException) {
            throw error
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            retentionAllowsProducers = false
            http.setAttachmentProducerReady(false)
            if (failure == null) failure = error
        }
        return true
    }

    private fun phase(phase: GatewayPhase, block: () -> Boolean) {
        try {
            ensureEffectsPermitted()
            if (SyncDiagnostics.measurePhase(phase.code, ::gatewayErrorKind, block = block)) more = true
        } catch (error: GatewayAuthException) {
            throw error
        } catch (_: GatewayAccountPausedException) {
            // Policy pause: this phase stops for the pass; the rest of the pass continues.
            accountPaused = true
        } catch (_: MobileBindingsException.SnapshotTooLarge) {
            // The refusing call already recorded the too-large marker and its kind; the failed phase keeps core_error 5.
        } catch (error: Exception) {
            val transient = error is IOException || error is JSONException ||
                error is MobileBindingsException || error is NumberFormatException
            if (!transient) throw error
            if (failure == null) failure = error
        } finally {
            // Writes the last throttled setup progress at the end of every phase, including after a stop.
            setupWriter.flush()
        }
    }

    /**
     * A phase that can never fail the pass. measurePhase records an ordinary failure as this phase's own record, so the
     * pass goes on and nothing is retried on its account. A cancellation is rethrown without any phase record, since a
     * cancelled pass is not a phase failure. Auth stays fatal; a JVM Error is not caught at all.
     */
    private fun optionalPhase(phase: GatewayPhase, block: () -> Boolean) {
        try {
            ensureEffectsPermitted()
            if (SyncDiagnostics.measurePhase(
                    phase.code,
                    ::gatewayErrorKind,
                    skipRecord = { it is CancellationException },
                    block = block,
                )
            ) more = true
        } catch (error: GatewayAuthException) {
            throw error
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            // Recorded by measurePhase; an optional phase neither sets the pass failure nor asks for a retry.
        }
    }

    private fun ensureEffectsPermitted() {
        if (!effectPermitted()) throw CancellationException("gateway pass cancelled")
    }

    private fun publish(report: JSONObject) {
        val response = http.postJson("/v1/capabilities", report.toString())
        if (response.isAccountPolicyDenial()) throw GatewayAccountPausedException()
        requireOk(response)
    }

    private fun bootstrap(): Boolean {
        val progress = client.snapshotProgress() ?: run {
            if (!canBeginSnapshot()) return false
            try {
                beginSnapshot(NativeSnapshotPurpose.RESYNC)
            } catch (error: MobileBindingsException.InvalidRequest) {
                // InvalidRequest is generic: an unfinished drain of an already-published generation,
                // count above high water, or a malformed cut. Never infer which. Drain (harmless
                // either way), stay in BOOTSTRAP, and report for bounded retry; a fresh generation is
                // staged once begin succeeds.
                drain()
                throw error
            }
        }
        return when (stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = true)) {
            Stage.OWN_RECORDS -> {
                enterRecovery(RecoveryReason.REUSED_DEVICE_IDENTITY)
                false
            }
            Stage.FINISHED -> {
                commitState { state.advance(SyncPhase.BOOTSTRAP_DRAINING) }
                finishBootstrap()
            }
            Stage.STAGING -> (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
            Stage.DEFERRED -> false
        }
    }

    private fun finishBootstrap(): Boolean {
        val remaining = drain()
        if (!remaining) {
            commitState { state.advance(SyncPhase.LIVE) }
            publish(capabilitiesForPhase())
        }
        return remaining
    }

    /**
     * Resumes an existing snapshot generation, or starts one authoritative compaction snapshot.
     * The latch is core-owned and clears only when projection promotion commits.
     */
    private fun repairContactProjection(): Boolean {
        if (!client.contactRepairRequired()) return false
        if (!client.serverCompactionSupported()) {
            throw GatewayTransportException("contact repair requires compaction snapshot support")
        }
        // receive() already spent this pass's page budget on any staged snapshot.
        if (client.snapshotProgress() != null || client.snapshotProjectionStatus()?.state == uniffi.peppy_mobile_bindings.NativeSnapshotProjectionState.DRAINING) return false
        val cut = snapshotForRepair ?: return false
        // Repair only a cut replay has consumed. A fresh cut fetched here could include
        // unreceived SMS commands and permanently turn those commands into history.
        if (cut.getString("high_water_cursor") != client.receiveCursor()) return false
        if (!canBeginSnapshot()) return false
        val progress = beginSnapshot(NativeSnapshotPurpose.RESYNC, cut)
        val staging = stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = false, verifiedCut = cut)
        if (staging == Stage.DEFERRED) return false
        if (staging != Stage.FINISHED) return (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
        val draining = drain()
        val status = client.snapshotProjectionStatus()
        if (status?.state == uniffi.peppy_mobile_bindings.NativeSnapshotProjectionState.FAILED) {
            throw GatewayTransportException("contact repair projection failed${status.reason?.let { ": $it" }.orEmpty()}")
        }
        return draining
    }

    private fun receive(): Boolean {
        fun stageForReceive(progress: NativeSnapshotProgress, verifiedCut: JSONObject? = null): Boolean {
            return when (stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = false, verifiedCut = verifiedCut)) {
                Stage.STAGING -> (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
                Stage.DEFERRED -> false
                else -> true // A finished generation still has to drain.
            }
        }
        client.snapshotProgress()?.let {
            val verifiedCut = if (client.contactRepairRequired() && it.highWater == client.receiveCursor()) {
                JSONObject()
                    .put("high_water_cursor", it.highWater)
                    .put("record_count", it.expectedRecords.toString())
                    .put("compaction_supported", it.serverCompactionGeneration != null)
                    .apply { it.serverCompactionGeneration?.let { generation -> put("compaction_generation", generation) } }
            } else null
            return stageForReceive(it, verifiedCut)
        }
        repeat(RECEIVE_PAGES) { pageIndex ->
            if (pageIndex > 0) ensureEffectsPermitted()
            val cursor = client.receiveCursor()
            val response = http.get("/v1/events?after=$cursor&limit=$EVENT_PAGE")
            if (response.code == 409) {
                if (!canBeginSnapshot()) return false
                val progress = try {
                    beginSnapshot(NativeSnapshotPurpose.RESYNC)
                } catch (_: MobileBindingsException.InvalidRequest) {
                    return false // Drain independently requests continuation if work remains.
                }
                return stageForReceive(progress)
            }
            val page = JSONObject(checkBody(response))
            val events = page.getJSONArray("events")
            for (index in 0 until events.length()) {
                val event = events.getJSONObject(index)
                if (client.ingestRaw(event.getJSONObject("envelope").toString().toByteArray(Charsets.UTF_8), event.getString("cursor")).state == NativeIngestState.JOURNALED) {
                    commandsProgressed = true
                }
            }
            page.optString("high_water_cursor").takeIf { it.isNotBlank() }?.let(client::observeServerHighWater)
            if (diagnosticsEnabled) received += events.length().toLong()
            if (events.length() < EVENT_PAGE) return false
            // An unchanged full page alone does not justify continuation; retry on the next ordinary wake.
            if (client.receiveCursor() == cursor) return false
        }
        return true
    }

    /** DEFERRED: a too-large marker or an append refusal stopped staging; nothing more to do this pass. */
    private enum class Stage { STAGING, FINISHED, OWN_RECORDS, DEFERRED }

    /** One staging request: progress, an impossible cut (restart), or own-device history (reused identity). */
    private sealed interface StageStep {
        class Manifest(val progress: NativeSnapshotProgress) : StageStep
        class Downloaded(val progress: NativeSnapshotProgress, val count: Int) : StageStep
        object ManifestUnavailable : StageStep
        object Impossible : StageStep
        object OwnRecords : StageStep
    }

    private fun beginSnapshot(
        purpose: NativeSnapshotPurpose,
        cut: JSONObject? = null,
        manifestAllowed: Boolean = true,
    ): NativeSnapshotProgress {
        val start = cut ?: JSONObject(checkBody(http.get("/v1/snapshot")))
        val generation = snapshotCompactionState(start).generation
        val progress = try {
            if (purpose == NativeSnapshotPurpose.RESYNC && manifestAllowed && snapshotManifestSupported(start)) {
                client.beginSnapshotWithManifest(
                    start.getString("high_water_cursor"), start.getString("record_count").toULong(), generation,
                )
            } else {
                client.beginSnapshotWithCompaction(
                    start.getString("high_water_cursor"), start.getString("record_count").toULong(), purpose, generation,
                )
            }
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            // Record ceiling: nothing was downloaded, so the short recheck window applies. Restore never uses the marker.
            if (purpose == NativeSnapshotPurpose.RESYNC) commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.SNAPSHOT_BEGIN) }
            throw error
        }
        if (purpose == NativeSnapshotPurpose.RESYNC) {
            commitState { state.clearHistoryTooLarge() }
            setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.CHECKING))
        }
        return progress
    }

    private fun probeSnapshotCapability() {
        snapshotForRepair = null
        client.setServerCompactionSupported(false)
        client.setServerOriginTagsSupported(false)
        val declaration = http.postJson("/v1/compaction/capability", "{}")
        if (declaration.isAccountPolicyDenial()) return pauseCompactionProbe()
        if (declaration.code == 401 || declaration.code == 403) throw GatewayAuthException()
        // A 404 is an older server; any other unavailable declaration is likewise fail-closed.
        if (!declaration.ok) {
            client.setServerCompactionState(false, false)
            return
        }
        val response = http.get("/v1/snapshot")
        if (response.isAccountPolicyDenial()) return pauseCompactionProbe()
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        if (!response.ok) {
            client.setServerCompactionState(false, false)
            return
        }
        var capacityCut: JSONObject? = null
        val readinessJson = try {
            val cut = JSONObject(checkBody(response))
            val state = snapshotCompactionState(cut)
            client.setServerOriginTagsSupported(snapshotOriginTagsSupported(cut))
            val readiness = client.setServerCompactionState(state.generation != null, state.active)
            capacityCut = cut
            if (state.generation != null) snapshotForRepair = cut
            readiness
        } catch (error: Exception) {
            client.setServerCompactionState(false, false)
            client.setServerOriginTagsSupported(false)
            throw error
        }
        // Local admission bookkeeping must not revoke an independently verified server capability.
        runCatching {
            capacityCut?.let { cut -> client.recordRecoverySnapshotCapacity(cut.getString("high_water_cursor"), cut.getString("record_count").toULong()) }
        }.onFailure {
            if (SyncDiagnostics.enabled) SyncDiagnostics.record(SyncTraceEvent.NATIVE_CALL, SyncTraceField.PHASE to GatewayPhase.COMPACTION_CAPABILITY.code, SyncTraceField.CORE_ERROR to 1L)
        }
        // The returned readiness is diagnostic-only. Its parsing cannot change the capability
        // result, trigger the failure fallback above, or alter this pass's outcome.
        if (diagnosticsEnabled) contactReadiness = BackgroundDiagnostics.gatewayReadiness(readinessJson)
    }

    /** Compaction is unknown while the account is read-only; the pass continues without it. */
    private fun pauseCompactionProbe() {
        accountPaused = true
        client.setServerCompactionState(false, false)
    }

    /** Validates the canonical server fence; legacy snapshot metadata is explicitly unsupported. */
    private data class SnapshotCompactionState(val generation: String?, val active: Boolean)

    private fun snapshotCompactionState(start: JSONObject): SnapshotCompactionState {
        val supported = when (val value = start.opt("compaction_supported")) {
            null, JSONObject.NULL -> false
            is Boolean -> value
            else -> throw JSONException("compaction_supported")
        }
        val active = when (val value = start.opt("compaction_active")) {
            null, JSONObject.NULL -> false
            is Boolean -> value
            else -> throw JSONException("compaction_active")
        }
        if (!supported) return SnapshotCompactionState(null, active)
        val generation = start.opt("compaction_generation") as? String ?: throw JSONException("compaction_generation")
        if (generation.toULongOrNull()?.toString() != generation) throw JSONException("compaction_generation")
        return SnapshotCompactionState(generation, active)
    }

    private fun snapshotOriginTagsSupported(start: JSONObject): Boolean = when (val value = start.opt("origin_tags_supported")) {
        null, JSONObject.NULL -> false
        is Boolean -> value
        else -> throw JSONException("origin_tags_supported")
    }

    private fun snapshotManifestSupported(start: JSONObject): Boolean = when (val value = start.opt("manifest_supported")) {
        null, JSONObject.NULL -> false
        is Boolean -> value
        else -> throw JSONException("manifest_supported")
    }

    /**
     * Stages until complete or [SNAPSHOT_STAGE_BUDGET_MS] has elapsed. An impossible cut (server
     * 400/409, an empty page before the expected count, or a page the core refuses) restarts
     * staging from a fresh `/v1/snapshot` at most once per pass; a second failure is reported for
     * bounded WorkManager retry.
     */
    private fun stage(initial: NativeSnapshotProgress, purpose: NativeSnapshotPurpose, detectOwnRecords: Boolean, verifiedCut: JSONObject? = null): Stage {
        // A too-large marker blocks resuming and restarting alike: no staging request until an attempt is allowed.
        if (!canBeginSnapshot()) return Stage.DEFERRED
        var progress = initial
        var restarted = false
        val startedAt = elapsedMs()
        val withinBudget = { elapsedMs() - startedAt < SNAPSHOT_STAGE_BUDGET_MS }
        // A 404/405 manifest route stays unavailable for the rest of this call, restarts included.
        var manifestAllowed = true
        while (true) {
            ensureEffectsPermitted()
            if (progress.receivedRecords >= progress.expectedRecords) {
                client.finishSnapshot(progress.generation)
                // A completed generation (including one resumed after the window) ends the too-large state.
                commitState { state.clearHistoryTooLarge() }
                return Stage.FINISHED
            }
            if (!withinBudget()) return Stage.STAGING
            when (val step = if (progress.manifest) stageManifestPage(progress, detectOwnRecords, withinBudget) else stageRecordsPage(progress, SNAPSHOT_PAGE, detectOwnRecords)) {
                StageStep.OwnRecords -> return Stage.OWN_RECORDS
                StageStep.ManifestUnavailable -> {
                    if (!canBeginSnapshot()) return Stage.DEFERRED
                    manifestAllowed = false
                    progress = beginSnapshot(purpose, cut = if (restarted) null else verifiedCut, manifestAllowed = false)
                }
                StageStep.Impossible -> {
                    if (restarted) throw GatewayTransportException("snapshot cut unavailable")
                    if (!canBeginSnapshot()) return Stage.DEFERRED
                    restarted = true
                    // Re-fetches /v1/snapshot (also on the contact-repair path), as the existing restart does.
                    progress = beginSnapshot(purpose, manifestAllowed = manifestAllowed) // obsoletes the broken staging generation
                }
                is StageStep.Manifest -> progress = step.progress
                is StageStep.Downloaded -> progress = step.progress
            }
            setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.DOWNLOADING, progress.receivedRecords.toLong(), progress.expectedRecords.toLong()))
        }
    }

    /**
     * Verifies one manifest page against the journal, then downloads exactly the run the core reports
     * missing. A 404/405 manifest route is [StageStep.ManifestUnavailable]; a refused or malformed page
     * is [StageStep.Impossible], which restarts the cut like a refused records page.
     */
    private fun stageManifestPage(progress: NativeSnapshotProgress, detectOwnRecords: Boolean, withinBudget: () -> Boolean): StageStep {
        // The server clamps the limit to its 5,000 maximum, the value it advertises.
        val response = http.get(
            "/v1/snapshot/manifest?high_water=${progress.highWater}&after=${progress.lastCursor}&limit=$SNAPSHOT_MANIFEST_PAGE${progress.serverCompactionGeneration?.let { "&compaction_generation=$it" } ?: ""}",
        )
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        if (response.code == 404 || response.code == 405) return StageStep.ManifestUnavailable
        if (response.code == 400 || response.code == 409) return StageStep.Impossible
        val entries = parseManifestEntries(checkBody(response)) ?: return StageStep.Impossible
        if (entries.isEmpty()) return StageStep.Impossible
        val manifest = try {
            client.appendSnapshotManifest(progress.generation, entries)
        } catch (_: MobileBindingsException.InvalidRequest) {
            return StageStep.Impossible
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.DOWNLOAD_BYTE_CAP) }
            throw error
        }
        var next = manifest.progress
        var missing = manifest.missing.toInt()
        while (missing > 0) {
            // A stop returns the last staged cursor: the core resumes the same manifest page from there.
            ensureEffectsPermitted()
            if (!withinBudget()) return StageStep.Manifest(next)
            when (val step = stageRecordsPage(next, minOf(missing, SNAPSHOT_PAGE), detectOwnRecords)) {
                is StageStep.Downloaded -> {
                    next = step.progress
                    missing -= step.count
                }
                else -> return step
            }
        }
        return StageStep.Manifest(next)
    }

    /** Strict manifest entries: `cursor` and `digest` are JSON strings and `flags` a JSON integer 0..3. Null when malformed. */
    private fun parseManifestEntries(body: String): List<NativeSnapshotManifestEntry>? {
        val entries = try {
            JSONObject(body).getJSONArray("entries")
        } catch (_: JSONException) {
            return null
        }
        val parsed = ArrayList<NativeSnapshotManifestEntry>(entries.length())
        for (index in 0 until entries.length()) {
            val entry = entries.optJSONObject(index) ?: return null
            val cursor = entry.opt("cursor") as? String ?: return null
            val digest = entry.opt("digest") as? String ?: return null
            val flags = entry.opt("flags") as? Int ?: return null
            if (flags !in 0..3) return null
            parsed += NativeSnapshotManifestEntry(cursor, digest, flags.toUByte())
        }
        return parsed
    }

    private fun stageRecordsPage(progress: NativeSnapshotProgress, limit: Int, detectOwnRecords: Boolean): StageStep {
        val response = http.get(
            "/v1/snapshot/records?high_water=${progress.highWater}&after=${progress.lastCursor}&limit=$limit${progress.serverCompactionGeneration?.let { "&compaction_generation=$it" } ?: ""}",
        )
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        val page = if (response.ok) JSONObject(checkBody(response)).getJSONArray("records") else null
        if (response.code == 400 || response.code == 409 || page?.length() == 0) return StageStep.Impossible
        if (page == null) throw GatewayTransportException("HTTP ${response.code}")
        val records = (0 until page.length()).map { index ->
            val row = page.getJSONObject(index)
            val envelope = row.getJSONObject("envelope")
            if (detectOwnRecords && envelope.optString("producer_device_id") == deviceId) return StageStep.OwnRecords
            NativeRawSnapshotRecord(row.getString("cursor"), envelope.toString().toByteArray(Charsets.UTF_8))
        }
        val staged = try {
            client.appendSnapshotRawPage(progress.generation, records)
        } catch (_: MobileBindingsException.InvalidRequest) {
            return StageStep.Impossible
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            // Byte cap after a download: the failed phase keeps core_error 5, with no worker failure and no retry.
            commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.DOWNLOAD_BYTE_CAP) }
            throw error
        }
        if (diagnosticsEnabled) snapshotReceived += records.size.toLong()
        return StageStep.Downloaded(staged, records.size)
    }

    /** `applied == 0` is not completion; only `snapshotRemaining == 0` ends a snapshot drain. */
    private fun drain(): Boolean {
        val startedAt = elapsedMs()
        var liveBatches = 0
        var snapshotDraining = false
        while (snapshotDraining || liveBatches < APPLY_BATCHES) {
            ensureEffectsPermitted()
            if (snapshotDraining && elapsedMs() - startedAt >= SNAPSHOT_DRAIN_BUDGET_MS) return true

            val report = client.applyPending(APPLY_BATCH.toULong())
            val progressed = report.applied + report.quarantined + report.drained + report.superseded
            if (progressed > 0uL) commandsProgressed = true
            if (diagnosticsEnabled) {
                this.progressed += progressed.toLong()
                snapshotRemaining = report.snapshotRemaining.toLong()
            }
            snapshotDraining = report.snapshotRemaining > 0uL
            if (snapshotDraining) {
                setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.ORGANIZING, remaining = report.snapshotRemaining.toLong()))
            } else {
                liveBatches++
                if (progressed < APPLY_BATCH.toULong()) return false
            }
        }
        return true
    }

    private fun upload(): Boolean {
        if (uploadSoftRejected) return false
        val batch = client.pendingOutboxJsonBatch(OUTBOX_BATCH.toULong())
        if (batch.isEmpty()) commitState { if (state.softRejection != null) state.clearSoftRejection() }
        for (envelope in batch) {
            ensureEffectsPermitted()
            val response = http.postJson("/v1/events", envelope)
            commitState { }
            when {
                response.ok -> {
                    client.ackOutbox(JSONObject(envelope).getString("envelope_id"))
                    commitState {
                        if (state.softRejection != null) {
                            state.clearSoftRejection()
                            more = true
                        }
                    }
                    if (diagnosticsEnabled) uploaded++
                    if (SyncDiagnostics.enabled) SyncDiagnostics.record(SyncTraceEvent.OUTBOX_ACK, SyncTraceField.COUNT to 1)
                }
                // Paused, not rejected: envelopes stay pending and unacked until access returns.
                response.isAccountPolicyDenial() -> {
                    // Like a soft rejection, the final upload of this pass does not POST again.
                    accountPaused = true
                    uploadSoftRejected = true
                    return false
                }
                response.code == 401 -> throw GatewayAuthException()
                response.code == 409 && response.errorCode == "idempotency_conflict" -> {
                    enterRecovery(RecoveryReason.PRODUCER_CONFLICT)
                    return false
                }
                response.code in 400..499 && response.code != 408 && response.code != 429 -> {
                    // Never acked (that would be a lie). A server code is a permanent decision; a
                    // code-less rejection may be transient infrastructure, so it is retried on later
                    // passes while DISPATCH still runs (mayEmit stays true) until it escalates.
                    val code = response.errorCode
                    commitState {
                        if (code != null) {
                            state.rejectOutbox(code)
                        } else {
                            val now = nowMs()
                            val soft = state.recordSoftRejection("http_${response.code}", now)
                            if (soft.escalates(now)) state.rejectOutbox(soft.code)
                            uploadSoftRejected = true
                        }
                    }
                    return false
                }
                else -> throw GatewayTransportException("HTTP ${response.code}")
            }
        }
        return batch.size >= OUTBOX_BATCH
    }

    private fun transferMedia(): Boolean {
        val result = media()
        if (diagnosticsEnabled) mediaTransferred += (result.uploaded + result.downloaded).toLong()
        when {
            result.failures.any { it.reason == MMS_ACCOUNT_PAUSED_REASON } -> {
                accountPaused = true
                return false
            }
            result.failures.any { it.reason == "auth" } -> throw GatewayAuthException()
            // The retained core queue retries on a later bounded gateway pass. Retrying this
            // otherwise productive pass would exhaust its WorkManager backoff on one attachment.
            result.failures.any { it.reason == "transient" } ->
                return result.more && (result.uploaded > 0 || result.downloaded > 0)
            // Quota and permanent errors remain in the local media queue for user-visible MMS
            // health/recovery. They must not reject unrelated SMS outbox envelopes.
            else -> return result.more && result.failures.none { it.reason in setOf("quota", "permanent", "invalid_media") }
        }
    }

    /** Durable app state first, then (best effort) the core's own restore guard. */
    private fun enterRecovery(reason: RecoveryReason) {
        commitState { state.requireRecovery(reason) }
        if (!sessionCurrent()) throw StaleGatewaySessionException()
        try {
            beginSnapshot(NativeSnapshotPurpose.RESTORE)
        } catch (_: Exception) {
            // The durable app state alone already blocks upload and carrier work.
        }
    }

    private fun commitState(commit: () -> Unit) {
        if (!commitSessionState(commit)) throw StaleGatewaySessionException()
    }

    private fun requireOk(result: HttpResult) {
        if (result.code == 401 || result.code == 403) throw GatewayAuthException()
        if (!result.ok) throw GatewayTransportException("HTTP ${result.code}")
    }

    private fun checkBody(result: HttpResult): String {
        requireOk(result)
        return result.body ?: throw GatewayTransportException("empty body")
    }

    private fun canBeginSnapshot(): Boolean = state.snapshotAttemptAllowed(nowMs())

    private fun capabilitiesForPhase(): JSONObject = when (state.phase) {
        SyncPhase.BOOTSTRAP, SyncPhase.BOOTSTRAP_DRAINING ->
            SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false, setupState = "importing")
        SyncPhase.LIVE -> JSONObject(capabilities.toString()).apply {
            getJSONObject("capabilities").put("setup", JSONObject().put("state", "ready"))
        }
        SyncPhase.RECOVERY_REQUIRED -> SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false)
    }

    companion object {
        const val EVENT_PAGE = 50
        const val RECEIVE_PAGES = 4
        const val SNAPSHOT_PAGE = 200
        const val SNAPSHOT_STAGE_BUDGET_MS = 20_000L
        /** The server's manifest maximum; a resumed generation needs no advertisement fetch. */
        const val SNAPSHOT_MANIFEST_PAGE = 5_000
        const val APPLY_BATCHES = 4
        const val APPLY_BATCH = 50
        const val SNAPSHOT_DRAIN_BUDGET_MS = 20_000L
        /** Minimum spacing of persisted setup-progress commits during a pass; the last value is always flushed. */
        const val SETUP_PROGRESS_WRITE_MS = 1_000L
        const val OUTBOX_BATCH = 50
    }
}

class GatewaySyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    /** Set only when this attempt ran [GatewaySync.run]; a pass that returned earlier has no value. */
    private var passProgress: Boolean? = null

    /** One-time and periodic passes share the core; never run two passes concurrently. */
    override suspend fun doWork(): Result = PASS.withLock {
        withContext(Dispatchers.IO) {
            val job = currentCoroutineContext()[kotlinx.coroutines.Job]
            if (!SyncDiagnostics.enabled) return@withContext runPass(job)
            val metadata = gatewayDiagnosticMetadata()
            val traceId = SyncDiagnostics.newTraceId()
            SyncDiagnostics.withTrace(traceId) {
                SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START, SyncTraceField.PARENT_ID to metadata.parent, SyncTraceField.TRACE_ID to metadata.requestTrace, SyncTraceField.ENQUEUED_MS to (metadata.enqueuedMs ?: 0L), SyncTraceField.ATTEMPT to runAttemptCount.toLong(), *metadata.delayFields())
                try {
                    runPass(job).also { result ->
                        val outcome = when (result) {
                            Result.success() -> GATEWAY_OUTCOME_SUCCESS
                            Result.retry() -> GATEWAY_OUTCOME_RETRY
                            else -> GATEWAY_OUTCOME_FAILURE
                        }
                        val progress = passProgress?.let { arrayOf(SyncTraceField.PROGRESS to if (it) 1L else 0L) }.orEmpty()
                        SyncDiagnostics.record(SyncTraceEvent.GATEWAY_END, SyncTraceField.SUCCESS to if (outcome == GATEWAY_OUTCOME_SUCCESS) 1 else 0, SyncTraceField.OUTCOME to outcome, *progress)
                    }
                } catch (error: Throwable) {
                    SyncDiagnostics.record(SyncTraceEvent.GATEWAY_END, SyncTraceField.SUCCESS to 0, SyncTraceField.OUTCOME to GATEWAY_OUTCOME_THROW)
                    throw error
                }
            }
        }
    }

    private fun runPass(job: kotlinx.coroutines.Job?): Result {
        GatewayStateStore(applicationContext).migrateRejectionPolicy(System.currentTimeMillis())
        GatewayStateStore(applicationContext).clearStaleSetupProgress()
        val captureHint = GatewayWork.beginPass(applicationContext)
        val result = pass(captureHint, job)
        if (result == Result.success()) GatewayWork.finishPass()
        return result
    }

    private fun pass(captureHint: Boolean, job: kotlinx.coroutines.Job?): Result {
        val callbacks = SmsCallbackStore(applicationContext)
        val mmsCallbacks = MmsCallbackStore(applicationContext)
        callbacks.purgeOlderThan(TimeUnit.DAYS.toMillis(7))
        // File cleanup is safe before a session opens: it never deletes a durable core attempt.
        mmsCallbacks.cleanup()
        // Callback aggregates owed to the core (crash between callback and core write).
        NativeGateway.open(applicationContext)?.let { SmsCallbackReconciler.replay(it, callbacks) }
        NativeGateway.open(applicationContext)?.let { MmsCallbackReconciler.replay(it, mmsCallbacks) }
        MmsCaptureWork.ensurePeriodic(applicationContext)
        SmsCaptureWork.ensurePeriodic(applicationContext)
        val smsReadGranted = ContextCompat.checkSelfPermission(applicationContext, Manifest.permission.READ_SMS) ==
            PackageManager.PERMISSION_GRANTED
        if (GatewayWork.shouldEnqueueSmsCapture(captureHint, smsReadGranted)) SmsCaptureWork.enqueue(applicationContext)
        // Not enrolled, database unopenable, or shared vault locked: nothing can be synced yet.
        val session = NativeGateway.session(applicationContext) ?: return Result.success()
        session.client.publishSendCancellationCapability(true)
        republishPhoneRulesCapability { session.client.publishPhoneRulesCapability(System.currentTimeMillis()) }
        val sendGranted = ContextCompat.checkSelfPermission(applicationContext, Manifest.permission.SEND_SMS) ==
            PackageManager.PERMISSION_GRANTED
        val routes = SimRoutes.current()
        val hostPolicy = GatewayPolicyHost(applicationContext)
        val policy = hostPolicy.decision(smsAvailable = sendGranted)
        val dismissalStatus = NotificationDismissalStatus(NativeNotificationDismissalStatusCore(session.client))
        val mmsEnabled = MmsPreferences(applicationContext).enabled && policy?.captureMms == true
        val mmsReceiveGranted = smsReadGranted && ContextCompat.checkSelfPermission(
            applicationContext,
            Manifest.permission.RECEIVE_MMS,
        ) == PackageManager.PERMISSION_GRANTED
        val binding = session.reachabilityBinding()
        val gatewayHttp = GatewayHttp(session.origin, session.bearerToken) { response ->
            ServerReachabilityState.recordResponse(binding, response)
        }
        val carrierDispatch = CarrierDispatchPass()
        // One `/v1/devices` read per gateway pass at most; the phone-rules phase and dispatch share it.
        val revocations = PassRevocationWiring(
            session.client,
            loadRoster = { loadRevokedRoster(applicationContext) },
            permitted = { job?.isActive != false },
            nowMs = System::currentTimeMillis,
        )
        val sync = GatewaySync(
            client = session.client,
            http = gatewayHttp,
            state = GatewayStateStore(applicationContext),
            deviceId = session.deviceId,
            dispatch = {
                revocations.dispatchRetirement(listed = session.client.pendingCommands().isNotEmpty())
                carrierDispatch.dispatch(
                    { MmsDispatcher(applicationContext, session.client, AndroidMmsCarrier(applicationContext), routes, sendGranted, mmsEnabled,
                        currentRoutes = SimRoutes::current, mayIssueEffect = { job?.isActive != false }).dispatch(proofBlockedSink = carrierDispatch.proofBlocked) },
                    { limit -> GatewayDispatchPolicy.sms(policy?.captureSms == true) {
                        SmsDispatcher(applicationContext, session.client, AndroidSmsCarrier(applicationContext), routes, sendGranted, callbacks,
                            currentRoutes = SimRoutes::current, mayIssueEffect = { job?.isActive != false }).dispatch(limit, carrierDispatch.proofBlocked)
                    } },
                )
            },
            capabilities = SimRoutes.capabilityReport(routes, sendGranted, mmsEnabled, mmsReceiveGranted, session.client.mmsContentVersion()) { MmsLimits.forSubscription(applicationContext, it) },
            media = {
                // Core filters uploads per object; downloads remain eligible for carrier commands.
                val http = gatewayHttp
                val tracked = ContactPhotoTransfer(session.client, http).trackedUploadIds()
                val remoteQuota = MmsRemoteQuota(applicationContext, session.client)
                session.client.enableDeferredGatewayMedia(
                    GatewayPolicyHost.onWifi(applicationContext),
                    hostPolicy.mediaWifiOnly,
                )
                MmsMediaTransfer(
                    session.client,
                    http,
                    applicationContext.noBackupFilesDir,
                    { it in tracked },
                    gatewayHttp.attachmentProducerReady() && remoteQuota.uploadsAllowed(http),
                    { remoteQuota.pause() },
                    { remoteQuota.confirmUploadCapacity() },
                    { session.client.pendingGatewayMediaUploads() },
                    { session.client.pendingGatewayMediaDownloads() },
                ).run()
                    .also { result ->
                        MmsTransferHealth(applicationContext).record(result.failures.filterNot { it.reason == MMS_ACCOUNT_PAUSED_REASON })
                        result.failures.filter { it.operation == "upload" && it.reason != "removed" && it.reason != MMS_ACCOUNT_PAUSED_REASON }.forEach { failure ->
                            runCatching { session.client.recordGatewayMediaFailure(failure.attachmentId, failure.reason) }
                        }
                    }
            },
            contacts = { ContactSyncHost.pass(applicationContext, session) },
            contactPhotos = { ContactPhotoTransfer(session.client, gatewayHttp).run() },
            cleanupMmsCiphertext = {
                val result = session.client.cleanupUploadedGatewayMmsCiphertext(16u)
                BackgroundDiagnostics.mmsCleanup(result.marked.toLong(), result.unlinked.toLong(), result.pendingUnlink.toLong())
            },
            messagingApp = { MessagingAppSync.forGateway(applicationContext, session.client).run() },
            phoneRules = { revocations.phoneRules { runPhoneRules(applicationContext, session.client) } },
            sessionCurrent = { NativeGateway.isCurrent(applicationContext, session) },
            commitSessionState = { commit -> NativeGateway.commitForSession(applicationContext, session, commit) },
            effectPermitted = { job?.isActive != false },
            publishNotificationDismissalStatus = { dismissalStatus.publish(hostPolicy.hostFacts(smsAvailable = sendGranted)) },
        )
        val result = try {
            sync.run()
        } catch (_: GatewayAuthException) {
            return Result.failure()
        } catch (_: StaleGatewaySessionException) {
            return Result.success()
        }
        passProgress = result.progress
        carrierDispatch.notifyWakes(result.commandsProgressed)
        if (result.accountPaused) AccountAccessState.onPolicyDenial(applicationContext)
        runCatching { AccountAccessState.refreshIfDue(applicationContext) }
        if (result.producersReady && NativeGateway.markProducerReady(applicationContext, session)) {
            MmsCaptureWork.resumeDeferred(applicationContext)
            if (GatewayWork.shouldEnqueueMmsCapture(captureHint, mmsEnabled, mmsReceiveGranted)) MmsCaptureWork.enqueue(applicationContext)
        } else if (captureHint) {
            GatewayWork.restoreCaptureHint(applicationContext)
        }
        val historyControlPublished = GatewayWork.publishAndScheduleMessageHistory(
            session.client,
            MmsPreferences(applicationContext).sourceGeneration,
            smsAvailable = true,
            mmsAvailable = MmsPreferences(applicationContext).enabled,
            permission = smsReadGranted,
            policy = policy?.captureSms == true || policy?.captureMms == true,
            smsPermissionGranted = smsReadGranted,
            mmsPermissionGranted = mmsReceiveGranted,
            smsCaptureAllowed = smsReadGranted && policy?.captureSms == true,
            mmsCaptureAllowed = result.producersReady && mmsEnabled && mmsReceiveGranted,
            deferMmsUnavailable = !result.producersReady,
            enqueueSms = { SmsCaptureWork.enqueue(applicationContext) },
            enqueueMms = { MmsCaptureWork.enqueue(applicationContext) },
        )
        if (historyControlPublished) GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.HISTORY_CONTROL)
        result.failure?.let { failure -> ServerReachabilityState.recordFailure(binding, failure) }
        return when {
            result.failure != null -> if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
            else -> {
                if (result.more) GatewayWork.enqueue(applicationContext, GatewayEnqueueCause.WORKER_CONTINUATION)
                Result.success()
            }
        }
    }

    private companion object {
        const val MAX_ATTEMPTS = 5
        val PASS = Mutex()
    }
}

private const val GATEWAY_OUTCOME_SUCCESS = 1L
private const val GATEWAY_OUTCOME_RETRY = 2L
private const val GATEWAY_OUTCOME_FAILURE = 3L
private const val GATEWAY_OUTCOME_THROW = 4L

private data class GatewayWorkerDiagnostic(val parent: Long, val requestTrace: Long, val enqueuedMs: Long?, val unavailable: Boolean) {
    fun delayFields(): Array<Pair<SyncTraceField, Long>> {
        val timestamp = enqueuedMs ?: return arrayOf(SyncTraceField.UNAVAILABLE to 1L)
        val now = SyncDiagnostics.nowMs()
        return if (unavailable || now < timestamp) arrayOf(SyncTraceField.UNAVAILABLE to 1L)
        else arrayOf(SyncTraceField.DELAY_MS to (now - timestamp))
    }
}

/** Diagnostics core-error code of a failed gateway phase, shared by every phase and by the phone-rules helpers. */
private fun gatewayErrorKind(error: Throwable): Long = when (error) {
    is MobileBindingsException.SnapshotTooLarge -> 5
    is MobileBindingsException.InvalidRequest -> 3
    is MobileBindingsException.Conflict -> 4
    is MobileBindingsException -> 9
    is IOException -> 1
    is JSONException, is NumberFormatException -> 2
    else -> 10
}

/**
 * Republishes this phone's phone-rules capability before the gateway sync is built. Cancellation is rethrown; any other
 * [Exception] is recorded as one phase record and the pass continues. A JVM [Error] is not caught here.
 */
internal fun republishPhoneRulesCapability(publish: () -> Unit) {
    try {
        publish()
    } catch (error: CancellationException) {
        throw error
    } catch (error: Exception) {
        recordPhoneRulesFailure(error)
    }
}

/** The revoked roster could not be read, so this gateway pass does not run the phone rules. It is recorded as the phase's failure. */
internal class PhoneRulesRosterUnavailable : Exception("phone rules roster unavailable")

/**
 * The phone-rules phase. A phone with no rule entries reads no roster and runs the rules pass as before. With entries,
 * a readable roster first retires the revoked writers' unattempted commands (which also forgets their rule sets), then
 * the rules pass runs. An unreadable roster skips the rules pass: the phase fails, so the pass goes on without it.
 * [permitted] is the pass's own cancellation check. The roster is a network wait, so it is checked again after the
 * roster arrives and after retirement; a cancelled pass throws cancellation, never the unavailable record.
 */
internal fun phoneRulesPhase(
    hasEntries: () -> Boolean,
    roster: () -> RevokedRoster,
    retire: (List<String>) -> Unit,
    permitted: () -> Boolean = { true },
    rules: () -> Boolean,
): Boolean {
    if (!hasEntries()) return rules()
    val known = roster()
    ensurePermitted(permitted)
    return when (known) {
        is RevokedRoster.Checked -> {
            retireRevokedWriters(known.revokedIds, retire)
            ensurePermitted(permitted)
            rules()
        }
        RevokedRoster.Unavailable -> throw PhoneRulesRosterUnavailable()
    }
}

private fun ensurePermitted(permitted: () -> Boolean) {
    if (!permitted()) throw CancellationException("gateway pass cancelled")
}

/**
 * The phone-rules and dispatch revocation work of one gateway pass. It owns the pass's single roster read: the
 * phone-rules phase and the dispatch retirement share it, and neither outlives the pass.
 */
internal class PassRevocationWiring(
    private val client: NativeClientInterface,
    loadRoster: () -> RevokedRoster,
    private val permitted: () -> Boolean,
    private val nowMs: () -> Long,
) {
    private val roster = PassRevokedRoster(loadRoster)

    /**
     * The phone-rules phase. The entry check goes through the overview because no cheaper existence read is exported:
     * the overview builds views and runs bookkeeping, so the check is not free and runs once per LIVE pass.
     */
    fun phoneRules(rules: () -> Boolean): Boolean = phoneRulesPhase(
        hasEntries = { client.phoneRulesOverview(nowMs()).entries.isNotEmpty() },
        roster = roster::get,
        retire = { client.retireUnattemptedCommandsFromProducers(it) },
        permitted = permitted,
        rules = rules,
    )

    /** Dispatch's revoked-writer retirement, behaving as before for a roster that could not be read. */
    fun dispatchRetirement(listed: Boolean) {
        retireRevokedForDispatch(roster, listed, client, nowMs()) { client.retireUnattemptedCommandsFromProducers(it) }
    }
}

/** Runs the phone-rules pass and posts its notices. Asks for another pass only when it changed something and more remains. */
private fun runPhoneRules(context: Context, client: NativeClientInterface): Boolean {
    val nowMs = System.currentTimeMillis()
    val utcOffsetMinutes = TimeZone.getDefault().getOffset(nowMs) / 60_000
    return phoneRulesPass(
        run = { client.runPhoneRules(nowMs, utcOffsetMinutes) },
        notices = { client.takePhoneRulesNotices() },
        post = { PluginRulesNotifier.post(context, it.toPluginRulesNotice()) },
    )
}

/**
 * One phone-rules pass: the core pass, then its notices. A failing notice read ends this pass's notices (the phase
 * guard records it) without touching the rest of the gateway pass.
 */
internal fun phoneRulesPass(
    run: () -> NativePhoneRulesReport,
    notices: () -> List<NativePhoneRulesNotice>,
    post: (NativePhoneRulesNotice) -> Unit,
): Boolean {
    val report = run()
    postPhoneRulesNotices(notices(), post)
    return phoneRulesWantsAnotherPass(report)
}

internal fun phoneRulesWantsAnotherPass(report: NativePhoneRulesReport): Boolean = report.more && report.progressed

/** Posts each notice on its own: a notice that fails to post is recorded and never drops the rest. */
internal fun postPhoneRulesNotices(notices: List<NativePhoneRulesNotice>, post: (NativePhoneRulesNotice) -> Unit) {
    notices.forEach { notice ->
        try {
            post(notice)
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            recordPhoneRulesFailure(error)
        }
    }
}

private fun recordPhoneRulesFailure(error: Throwable) {
    if (!SyncDiagnostics.enabled) return
    SyncDiagnostics.record(
        SyncTraceEvent.GATEWAY_PHASE,
        SyncTraceField.PHASE to BackgroundDiagnostics.PHONE_RULES_PHASE,
        SyncTraceField.SUCCESS to 0,
        SyncTraceField.CORE_ERROR to gatewayErrorKind(error),
    )
}

private fun GatewaySyncWorker.gatewayDiagnosticMetadata(): GatewayWorkerDiagnostic {
    val data = inputData
    val sessionMatches = data.keyValueMap.containsKey(GatewayWork.DIAGNOSTIC_SESSION) &&
        data.getLong(GatewayWork.DIAGNOSTIC_SESSION, 0L) == SyncDiagnostics.currentSessionToken()
    val hasTimestamp = data.keyValueMap.containsKey(GatewayWork.DIAGNOSTIC_ENQUEUED_MS)
    return GatewayWorkerDiagnostic(
        parent = if (sessionMatches) data.getLong(GatewayWork.DIAGNOSTIC_PARENT, 0L) else 0L,
        requestTrace = if (sessionMatches) data.getLong(GatewayWork.DIAGNOSTIC_REQUEST_TRACE, 0L) else 0L,
        enqueuedMs = if (sessionMatches && hasTimestamp) data.getLong(GatewayWork.DIAGNOSTIC_ENQUEUED_MS, 0L) else null,
        unavailable = !sessionMatches || !hasTimestamp,
    )
}
