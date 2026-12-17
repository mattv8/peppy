package dev.peppy.mobile

import android.content.Context
import android.os.Build
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.gateway.MessageHistoryRequestCoordinator
import dev.peppy.mobile.sms.DispatchSummary
import dev.peppy.mobile.sms.SmsDispatcher
import java.util.concurrent.TimeUnit
import uniffi.peppy_mobile_bindings.NativeClientInterface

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
    RCS_GROUP_NAME_CAPABILITY(30),
    RCS_GROUP_NAME_RESULT(31),
    RCS_READ(32),
    RCS_REACTION_RESULT(33),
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
        if (cause == GatewayEnqueueCause.SMS_CAPTURE || cause == GatewayEnqueueCause.MMS_CAPTURE) {
            RcsSendWake.notifyLocalConversationsCaptured()
        }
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
