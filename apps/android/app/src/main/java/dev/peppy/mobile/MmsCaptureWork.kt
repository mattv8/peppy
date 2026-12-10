package dev.peppy.mobile

import android.content.Context
import androidx.core.content.ContextCompat
import androidx.work.BackoffPolicy
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.ListenableWorker
import androidx.work.Operation
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.PeriodicWorkRequest
import androidx.work.WorkManager
import androidx.work.workDataOf
import dev.peppy.mobile.diagnostics.SyncDiagnosticStage
import dev.peppy.mobile.diagnostics.SyncDiagnosticReason
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.mms.MmsBackfillPause
import dev.peppy.mobile.mms.MmsBackfillPhase
import dev.peppy.mobile.mms.MmsBackfillRecheck
import dev.peppy.mobile.mms.MmsBackfillRecheckConditions
import dev.peppy.mobile.mms.MmsBackfillRecheckOutcome
import dev.peppy.mobile.mms.MmsBackfillRecheckRequest
import dev.peppy.mobile.mms.MmsBackfillRecheckState
import dev.peppy.mobile.mms.MmsBackfillScanPlan
import dev.peppy.mobile.mms.MmsCaptureHintScheduler
import dev.peppy.mobile.mms.MmsCaptureHints
import dev.peppy.mobile.mms.MmsCaptureHintScheduleSink
import dev.peppy.mobile.mms.MmsCaptureScheduleSink
import dev.peppy.mobile.mms.MmsCaptureSummary
import dev.peppy.mobile.mms.MmsLegacyBackfillState
import dev.peppy.mobile.mms.MmsPreferences
import dev.peppy.mobile.mms.mmsReceiveGranted
import dev.peppy.mobile.sms.MmsCaptureLifecycle
import dev.peppy.mobile.sms.RcsProviderRowRouter
import java.util.concurrent.TimeUnit
import java.util.concurrent.Executor
import kotlinx.coroutines.CancellationException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeMmsAcquisitionInput
import uniffi.peppy_mobile_bindings.NativeMmsAcquisitionState
import uniffi.peppy_mobile_bindings.NativeMmsBackfillDirection
import uniffi.peppy_mobile_bindings.NativeMmsBackfillPhase
import uniffi.peppy_mobile_bindings.NativeMmsBackfillRecheckConditions
import uniffi.peppy_mobile_bindings.NativeMmsBackfillRecheckOutcome
import uniffi.peppy_mobile_bindings.NativeMmsLegacyBackfillState
import uniffi.peppy_mobile_bindings.NativeMmsPreviewState


/** Binding from scheduled work to one bounded capture pass; replaced only by scheduling tests. */
internal fun interface MmsCaptureRunner {
    fun run(context: Context, manualRecheck: Boolean, providerChanged: Boolean): MmsCaptureSummary
}

internal class PeriodicWorkRegistration(
    private val workName: String,
    // Sits before buildRequest so trailing-lambda callers still bind to buildRequest.
    private val enqueue: (WorkManager, String, ExistingPeriodicWorkPolicy, PeriodicWorkRequest) -> Operation = {
        workManager, name, policy, request -> workManager.enqueueUniquePeriodicWork(name, policy, request)
    },
    private val buildRequest: () -> PeriodicWorkRequest,
) {
    private class Claim(val workManager: WorkManager)
    private val lock = Any()
    private var current: Claim? = null

    fun ensure(workManager: WorkManager) {
        val claim = synchronized(lock) {
            if (current?.workManager === workManager) return
            Claim(workManager).also { current = it }
        }
        try {
            val operation = enqueue(workManager, workName, ExistingPeriodicWorkPolicy.KEEP, buildRequest())
            operation.result.addListener({
                try {
                    operation.result.get()
                } catch (_: Throwable) {
                    synchronized(lock) { if (current === claim) current = null }
                }
            }, DIRECT_EXECUTOR)
        } catch (t: Throwable) {
            synchronized(lock) { if (current === claim) current = null }
            throw t
        }
    }

    private companion object {
        val DIRECT_EXECUTOR = Executor { it.run() }
    }
}

/** Offline-only reconciliation for provider rows. Network upload remains GatewayWork's concern. */
object MmsCaptureWork {
    const val NAME = "peppy-mms-capture"
    const val PERIODIC_NAME = "peppy-mms-capture-periodic"
    private val periodicRegistration = PeriodicWorkRegistration(PERIODIC_NAME) {
        PeriodicWorkRequestBuilder<MmsCaptureWorker>(15, TimeUnit.MINUTES)
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
            .build()
    }

    @Volatile internal var runner = MmsCaptureRunner { context, manualRecheck, providerChanged ->
        MmsCapture.run(context, manualRecheck, providerChanged)
    }

    fun enqueue(context: Context) = hintScheduler.requestNormal(scheduleSink(context))
    fun refresh(context: Context) = hintScheduler.replace(scheduleSink(context, manualRecheck = true))

    /** Provider observer and WAP hints bypass unchanged-failure backoff for one coalesced pass. */
    fun enqueueProviderHint(context: Context) {
        MmsCaptureHints.record(context)
        hintScheduler.requestHint(hintScheduleSink(context))
    }

    /** Starts provider observation and bounded reconciliation after a permission or foreground change. */
    fun onPermissionOrForeground(context: Context) {
        MmsCaptureLifecycle.ensureObserver(context)
        if (MmsPreferences(context).enabled && mmsReceiveGranted(context)) {
            enqueue(context.applicationContext)
            ensurePeriodic(context.applicationContext)
        }
    }

    internal data class DeferredCapture(val manualRecheck: Boolean, val providerChanged: Boolean)

    internal fun deferUntilProducerReady(context: Context, manualRecheck: Boolean, providerChanged: Boolean) {
        val prefs = context.getSharedPreferences(DEFERRED_CAPTURE, Context.MODE_PRIVATE)
        prefs.edit()
            .putBoolean(DEFERRED_MANUAL, prefs.getBoolean(DEFERRED_MANUAL, false) || manualRecheck)
            .putBoolean(DEFERRED_PROVIDER, prefs.getBoolean(DEFERRED_PROVIDER, false) || providerChanged)
            .commit()
    }

    internal fun consumeDeferredCapture(context: Context): DeferredCapture? {
        val prefs = context.getSharedPreferences(DEFERRED_CAPTURE, Context.MODE_PRIVATE)
        val manual = prefs.getBoolean(DEFERRED_MANUAL, false)
        val provider = prefs.getBoolean(DEFERRED_PROVIDER, false)
        if (!manual && !provider && !prefs.contains(DEFERRED_MANUAL)) return null
        if (!prefs.edit().clear().commit()) return null
        return DeferredCapture(manual, provider)
    }

    internal fun resumeDeferred(context: Context) {
        val deferred = consumeDeferredCapture(context) ?: return
        if (deferred.providerChanged) MmsCaptureHints.record(context)
        if (deferred.manualRecheck) refresh(context) else enqueue(context)
    }

    internal fun handleResult(context: Context, result: MmsCaptureSummary) {
        if (result.captured > 0) GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.MMS_CAPTURE)
        hintScheduler.requestContinuation(result.more, scheduleSink(context))
    }

    private fun handleHintResult(context: Context, result: MmsCaptureSummary) {
        if (result.captured > 0) GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.MMS_CAPTURE)
        if (result.more) hintScheduler.requestHint(hintScheduleSink(context))
    }

    internal fun recordHintFailure(kind: Long) {
        if (!SyncDiagnostics.enabled) return
        SyncDiagnostics.record(
        SyncTraceEvent.CAPTURE_PROGRESS,
        SyncTraceField.STAGE to SyncDiagnosticStage.MMS,
        SyncTraceField.REASON to SyncDiagnosticReason.CORE_ERROR,
        SyncTraceField.COUNT to kind,
    )
    }

    fun ensurePeriodic(context: Context) {
        periodicRegistration.ensure(WorkManager.getInstance(context))
    }

    private fun schedule(
        context: Context,
        name: String,
        policy: ExistingWorkPolicy,
        delayed: Boolean,
        manualRecheck: Boolean,
        managedWork: Boolean,
        hintWork: Boolean = false,
    ) {
        val request = OneTimeWorkRequestBuilder<MmsCaptureWorker>()
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
            .setInputData(workDataOf(MANUAL_RECHECK to manualRecheck, MANAGED_WORK to managedWork, HINT_WORK to hintWork))
            .apply { if (delayed) setInitialDelay(15, TimeUnit.SECONDS) }
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(name, policy, request)
    }

    private fun scheduleSink(context: Context, manualRecheck: Boolean = false) = MmsCaptureScheduleSink { policy, delayed ->
        schedule(context, NAME, policy, delayed, manualRecheck, managedWork = true)
    }

    private fun hintScheduleSink(context: Context) = MmsCaptureHintScheduleSink { token, onFailure ->
        try {
            val request = OneTimeWorkRequestBuilder<MmsCaptureWorker>()
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
                .setInputData(workDataOf(HINT_WORK to true))
                .setInitialDelay(15, TimeUnit.SECONDS)
                .build()
            val operation = WorkManager.getInstance(context).enqueueUniqueWork(HINT_NAME, ExistingWorkPolicy.APPEND_OR_REPLACE, request)
            operation.result.addListener({
                try { operation.result.get() } catch (_: Exception) {
                    recordHintFailure(HINT_FAILURE_ENQUEUE)
                    onFailure(token)
                }
            }, ContextCompat.getMainExecutor(context))
        } catch (_: Exception) {
            recordHintFailure(HINT_FAILURE_ENQUEUE)
            onFailure(token)
        }
    }

    private const val DEFERRED_CAPTURE = "peppy-mms-retention-deferred"
    private const val DEFERRED_MANUAL = "manual"
    private const val DEFERRED_PROVIDER = "provider"
    internal const val MANUAL_RECHECK = "manual-mms-recheck"
    internal const val MANAGED_WORK = "managed-mms-capture-work"
    internal const val HINT_WORK = "mms-provider-hint-work"
    internal const val HINT_NAME = "peppy-mms-capture-hint"
    private const val HINT_FAILURE_ENQUEUE = 1L
    private const val HINT_FAILURE_RECOVERY = 2L
    internal const val HINT_FAILURE_POSTPROCESS = 3L
    private const val HINT_FAILURE_CAPTURE = 4L
    internal val hintScheduler = MmsCaptureHintScheduler()

    internal fun isManagedData(inputData: Data): Boolean =
        if (inputData.keyValueMap.containsKey(MANAGED_WORK)) inputData.getBoolean(MANAGED_WORK, false)
        else inputData.keyValueMap.containsKey(MANUAL_RECHECK)

    internal fun isHintData(inputData: Data) = inputData.getBoolean(HINT_WORK, false)

    internal fun runWorkerPass(
        context: Context,
        inputData: Data,
        onSuccess: (MmsCaptureSummary) -> Unit = {},
        run: (manualRecheck: Boolean, providerChanged: Boolean) -> MmsCaptureSummary,
    ): ListenableWorker.Result {
        val hintWork = isHintData(inputData)
        val managedWork = isManagedData(inputData) && !hintWork
        if (hintWork) hintScheduler.beginHintPass() else hintScheduler.beginPass(managedWork)
        var consumedHint = false
        var completed = false
        try {
            consumedHint = MmsCaptureHints.consumeProviderChange(context)
            val result = run(inputData.getBoolean(MANUAL_RECHECK, false), consumedHint)
            if (hintWork) handleHintResult(context, result) else handleResult(context, result)
            onSuccess(result)
            completed = true
            return ListenableWorker.Result.success()
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            if (!hintWork) return ListenableWorker.Result.retry()
            recordHintFailure(HINT_FAILURE_CAPTURE)
            if (consumedHint) MmsCaptureHints.record(context)
            try { enqueue(context) } catch (_: Exception) {
                recordHintFailure(HINT_FAILURE_RECOVERY)
            }
            completed = true
            return ListenableWorker.Result.success()
        } finally {
            try {
                if (!completed && consumedHint) MmsCaptureHints.record(context)
            } finally {
                if (!hintWork) hintScheduler.finishPass(managedWork)
            }
        }
    }
}


internal class NativeCore(internal val client: NativeClientInterface) : MmsCaptureCore {
    override val providerRouter = RcsProviderRowRouter(client::gatewayRouteRcsProviderRowJson)
    override fun begin(input: NativeMmsAcquisitionInput) = client.beginMmsAcquisitionOutcome(input)
    override fun requestManualRecheck(generation: String, scope: String, limit: Int) =
        client.requestMmsRecheck(generation, scope, limit.toULong()).toInt()
    override fun setState(id: String, state: NativeMmsAcquisitionState, reason: String?) = client.setMmsAcquisitionState(id, state, reason)
    override fun migrate(generation: String, scope: String, legacy: MmsLegacyBackfillState) =
        client.migrateMmsBackfillState(generation, scope, NativeMmsLegacyBackfillState(legacy.historyBaseline, legacy.importHistory, legacy.recheckCursor))

    override fun plans(generation: String, scope: String, observedMaxId: String) =
        client.planMmsBackfillScans(generation, scope, observedMaxId).map {
            MmsBackfillScanPlan(
                MmsBackfillPhase.valueOf(it.phase.name),
                it.cursor,
                it.historyUpperBound,
                it.historyComplete,
                it.paused,
                it.budget.coerceAtMost(Int.MAX_VALUE.toULong()).toInt(),
                it.descending,
                it.historyFloor,
                it.providerRescanToken,
                it.liveGapToken,
                it.pause?.let { pause -> MmsBackfillPause.valueOf(pause.name) },
            )
        }

    override fun advance(generation: String, scope: String, phase: MmsBackfillPhase, providerId: String) =
        client.advanceMmsBackfillPage(generation, scope, NativeMmsBackfillPhase.valueOf(phase.name), providerId)

    override fun finish(generation: String, scope: String, phase: MmsBackfillPhase, bound: String, exhausted: Boolean) =
        client.finishMmsBackfillPhase(generation, scope, NativeMmsBackfillPhase.valueOf(phase.name), bound, exhausted)

    override fun commitProviderRescanPage(
        generation: String,
        scope: String,
        token: String,
        expectedCursor: String?,
        lastDurableId: String?,
        exhausted: Boolean,
    ) = client.commitMmsProviderRescanPage(generation, scope, token, expectedCursor, lastDurableId, exhausted)

    override fun commitLiveGapPage(
        generation: String,
        scope: String,
        token: String,
        expectedCursor: String?,
        lastDurableId: String?,
        exhausted: Boolean,
    ) = client.commitMmsLiveGapPage(generation, scope, token, expectedCursor, lastDurableId, exhausted)

    override fun dueRechecks(generation: String, scope: String, nowMs: Long, conditions: MmsBackfillRecheckConditions): MmsBackfillRecheck {
        return nativeRecheck(client.mmsBackfillDueRechecks(
            generation,
            scope,
            nowMs,
            NativeMmsBackfillRecheckConditions(
                conditions.charging,
                conditions.capacityChanged,
                conditions.explicitRefresh,
                conditions.providerChanged,
            ),
        ))
    }
    private fun nativeRecheck(recheck: uniffi.peppy_mobile_bindings.NativeMmsBackfillRecheck): MmsBackfillRecheck {
        return MmsBackfillRecheck(
            recheck.requests.map {
                MmsBackfillRecheckRequest(
                    providerMessageId = it.providerMessageId,
                    incoming = it.direction == NativeMmsBackfillDirection.INCOMING,
                    acquisitionId = it.acquisitionId,
                    state = MmsBackfillRecheckState.valueOf(it.state.name),
                )
            },
            recheck.budget.coerceAtMost(Int.MAX_VALUE.toULong()).toInt(),
            recheck.continuationDue,
        )
    }
    override fun recordRecheckOutcome(acquisitionId: String, nowMs: Long, outcome: MmsBackfillRecheckOutcome, conditions: MmsBackfillRecheckConditions) {
        client.recordMmsBackfillRecheckOutcome(
            acquisitionId,
            nowMs,
            when (outcome) {
                MmsBackfillRecheckOutcome.VERIFIED -> NativeMmsBackfillRecheckOutcome.VERIFIED
                else -> NativeMmsBackfillRecheckOutcome.valueOf(outcome.name)
            },
            NativeMmsBackfillRecheckConditions(
                conditions.charging,
                conditions.capacityChanged,
                conditions.explicitRefresh,
                conditions.providerChanged,
            ),
        )
    }
    override fun pendingMediaBytes() = client.mmsPendingMediaBytes().toLong()
    override fun prepareAttachment(path: String, mediaType: String, name: String) = client.prepareAttachment(path, mediaType, name).attachmentId
    override fun mapPart(id: String, providerPartId: String, attachmentId: String) = client.setMmsAcquisitionPart(id, providerPartId, attachmentId)
    override fun setPartMetadata(id: String, providerPartId: String, width: Int?, height: Int?, durationMs: Long?, thumbnailAttachmentId: String?) =
        client.setMmsAcquisitionPartMetadata(
            id,
            providerPartId,
            width?.toUInt(),
            height?.toUInt(),
            durationMs?.toULong(),
            thumbnailAttachmentId,
        )
    override fun complete(id: String) { client.completeMmsAcquisition(id) }

    override fun mappedParts(id: String): Map<String, String> =
        client.mmsAcquisitionParts(id).associate { it.providerPartId to it.attachmentId }
    override fun previewStates(id: String): Map<String, NativeMmsPreviewState> =
        client.mmsAcquisitionParts(id).associate { it.providerPartId to it.previewState }
    override fun acquisitionParts(id: String): MmsAcquisitionPartsSnapshot {
        val mapped = mutableMapOf<String, String>()
        val previews = mutableMapOf<String, NativeMmsPreviewState>()
        client.mmsAcquisitionParts(id).forEach {
            mapped[it.providerPartId] = it.attachmentId
            previews[it.providerPartId] = it.previewState
        }
        return MmsAcquisitionPartsSnapshot(mapped, previews)
    }
    override fun setPartPreviewState(id: String, providerPartId: String, state: NativeMmsPreviewState) =
        client.setMmsAcquisitionPartPreviewState(id, providerPartId, state)
    override fun discardAttachment(id: String) {
        client.discardUnreferencedAttachment(id)
    }
}
