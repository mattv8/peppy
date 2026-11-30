package dev.peppy.mobile

import android.content.Context
import androidx.work.BackoffPolicy
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkInfo
import androidx.work.WorkerParameters
import dev.peppy.mobile.diagnostics.SyncDiagnosticReason
import dev.peppy.mobile.diagnostics.SyncDiagnosticStage
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.diagnostics.captureProgress
import dev.peppy.mobile.diagnostics.captureTimed
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.phoneread.PhoneReadIngest
import dev.peppy.mobile.sms.SmsProviderException
import dev.peppy.mobile.sms.SmsProviderPage
import dev.peppy.mobile.sms.SmsProviderRecord
import dev.peppy.mobile.telephony.SimRoutes
import dev.peppy.mobile.sms.ProviderAcquisitionRoute
import dev.peppy.mobile.sms.RcsProviderRowRouter
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull


enum class SmsAcquisitionState { PENDING, UNAVAILABLE, COMPLETE, PAUSED }

data class SmsAcquisitionInput(
    val sourceGeneration: String,
    val subscriptionId: String,
    val providerMessageId: String,
    val providerThreadId: String?,
    val incoming: Boolean,
    val senderAddress: String?,
    val recipients: List<String>,
    val body: String,
    val imported: Boolean,
    val sentAtMs: Long?,
    val dateSentMs: Long?,
    val creator: String?,
    val providerRead: Boolean?,
    val sourceRowFingerprint: String = "",
    /** The `SMS_RECEIVED` identity derived from this row's evidence, for incoming rows only. */
    val broadcastId: String? = null,
)

data class SmsAcquisition(val id: String, val input: SmsAcquisitionInput, val state: SmsAcquisitionState, val reason: String?)

/** The core owns persisted scan state, including frozen history baselines and capacity pausing. */
internal data class SmsCapturePlan(
    val sourceGeneration: String,
    val imported: Boolean,
    val checkpoint: Long?,
    val subscriptionId: String = SmsCapture.PROVIDER_SCOPE,
    val pendingRecheckCursor: String? = null,
    val historyUpperBound: Long? = null,
    val historyComplete: Boolean = false,
    val paused: Boolean = false,
    val descending: Boolean = false,
    val historyFloor: Long? = null,
    /** Core-admitted text-history rows for this pass; live/recheck remain at [PAGE]. */
    val budget: Int = 50,
    /** Only unmetered/charging facts may promptly schedule the next admitted history page. */
    val allowHistoryContinuation: Boolean = false,
)

/** Core-owned frozen sweep state for IDs at or below forward scan checkpoints. */
internal data class SmsReconciliationPlan(
    val sourceGeneration: String,
    val subscriptionId: String,
    val cursor: Long?,
    val upperBound: Long,
    /** Rows at or below the frozen history baseline are imported history (read, no banner). */
    val historyUpperBound: Long? = null,
    val floor: Long? = null,
)

internal data class SmsReconciliationResult(
    val summary: SmsCaptureSummary,
    val cursor: Long?,
    val exhausted: Boolean,
)

internal data class SmsLiveGapPlan(
    val sourceGeneration: String,
    val subscriptionId: String,
    val upperBound: Long,
    val floor: Long,
    val cursor: Long?,
    val token: String,
)

internal data class SmsLiveGapResult(
    val summary: SmsCaptureSummary,
    val lastDurableId: Long?,
    val exhausted: Boolean,
)

internal enum class SmsCompletion {
    /** A new message was published. */
    CAPTURED,
    /** The row reconciled to an existing message. */
    DUPLICATE,
    /** The core made the row terminal (for example an ambiguous reconciliation); never retried. */
    UNAVAILABLE,
}

/** The core cannot accept a new row now: its pending queue is full or history is paused. */
internal class SmsCaptureCapacityException : IllegalStateException("SMS acquisition capacity reached")

internal interface SmsCaptureCore {
    val providerRouter: RcsProviderRowRouter get() = RcsProviderRowRouter.acquireAll()
    /** Rust returns a durable, rotated page of pending rows after [afterId]. */
    fun acquisitions(afterId: String?, limit: Int): List<SmsAcquisition>
    /**
     * Durably records a provider row. Unrepresentable content returns an UNAVAILABLE acquisition;
     * [SmsCaptureCapacityException] means backpressure; any other exception is a core failure.
     */
    fun begin(input: SmsAcquisitionInput): SmsAcquisition
    /** Publishes a pending acquisition. */
    fun complete(id: String): SmsCompletion
    fun setState(id: String, state: SmsAcquisitionState, reason: String?)
    fun setCheckpoint(sourceGeneration: String, subscription: String, imported: Boolean, providerId: String)
}

internal interface SmsCaptureProvider {
    fun page(afterId: Long, limit: Int): SmsProviderPage
    fun descendingPage(cursor: Long?, upperBound: Long, floor: Long?, limit: Int): SmsProviderPage
    fun read(id: Long): SmsProviderRecord?
}

data class SmsCaptureSummary(
    val captured: Int = 0,
    val pending: Int = 0,
    val unavailable: Int = 0,
    val paused: Int = 0,
    val more: Boolean = false,
    val providerError: Boolean = false,
    val pendingRecheckCursor: String? = null,
    /** The frozen history bound was observed drained; the adapter must acknowledge it in core. */
    val historyExhausted: Boolean = false,
    /** The core rejected or failed a call; distinct from Android provider read/permission errors. */
    val coreError: Boolean = false,
    /** Diagnostic-only aggregate: rows that reached capture processing in this bounded pass. */
    val processed: Int = 0,
    /** Diagnostic-only aggregate: rows returned by capture provider queries. */
    val rowsQueried: Int = 0,
    /** Diagnostic-only aggregate: a durable checkpoint or pending-recheck cursor moved. */
    val advanced: Boolean = false,
    /** Diagnostic-only aggregate: the bounded pass stopped because its time budget elapsed. */
    val budgetExhausted: Boolean = false,
    /** Provider rows observed by the live/history scan, excluding pending-acquisition rechecks. */
    val scanObservations: Int = 0,
)

internal fun mergeSmsCaptureSummaries(left: SmsCaptureSummary, right: SmsCaptureSummary) = SmsCaptureSummary(
    left.captured + right.captured, left.pending + right.pending, left.unavailable + right.unavailable,
    left.paused + right.paused, left.more || right.more, left.providerError || right.providerError,
    right.pendingRecheckCursor ?: left.pendingRecheckCursor, left.historyExhausted || right.historyExhausted,
    left.coreError || right.coreError, left.processed + right.processed, left.rowsQueried + right.rowsQueried, left.advanced || right.advanced,
    left.budgetExhausted || right.budgetExhausted,
    left.scanObservations + right.scanObservations,
)

/** Host-owned binding from scheduled Android work to the generated core adapter. */
internal fun interface SmsCaptureRunner {
    fun run(context: Context): SmsCaptureSummary

    fun run(context: Context, shouldYield: () -> Boolean): SmsCaptureSummary = run(context)
}

/** Offline provider scheduling; a missing generated adapter retries rather than claiming capture succeeded. */
object SmsCaptureWork {
    const val NAME = "peppy-sms-capture"
    const val PERIODIC_NAME = "peppy-sms-capture-periodic"

    @Volatile internal var runner: SmsCaptureRunner? = null
    private val executionMutex = Mutex()
    private val waitingOneTimeRuns = java.util.concurrent.atomic.AtomicInteger(0)
    /** A hint that arrived while a pass may already be past the provider rows it changed. */
    private val hintCount = java.util.concurrent.atomic.AtomicInteger(0)

    /** Coalesced hint: KEEP drops it while a pass runs, so the running pass re-checks [hintCount]. */
    fun enqueue(context: Context) {
        hintCount.incrementAndGet()
        schedule(context, ExistingWorkPolicy.KEEP, SmsCaptureRequestSource.DEFAULT)
    }

    /** Provider-observer path requests immediate unique work. */
    internal fun enqueueObserver(context: Context) {
        hintCount.incrementAndGet()
        schedule(context, ExistingWorkPolicy.KEEP, SmsCaptureRequestSource.OBSERVER)
    }

    internal fun takeHint(): Boolean = takeHintCount() > 0

    internal fun hasPendingHint(): Boolean = hintCount.get() > 0

    internal fun takeHintCount(): Int = hintCount.getAndSet(0)

    /** Append a bounded pass behind the active worker: KEEP would discard this continuation. */
    internal fun enqueueContinuation(context: Context) =
        schedule(context, ExistingWorkPolicy.APPEND_OR_REPLACE, SmsCaptureRequestSource.CONTINUATION)

    internal fun hasWaitingOneTimeRun() = waitingOneTimeRuns.get() > 0

    internal suspend fun <T> serialized(oneTime: Boolean = false, block: suspend () -> T): T {
        var waiting = oneTime
        if (waiting) waitingOneTimeRuns.incrementAndGet()
        try {
            return executionMutex.withLock {
                if (waiting) {
                    waitingOneTimeRuns.decrementAndGet()
                    waiting = false
                }
                block()
            }
        } finally {
            if (waiting) waitingOneTimeRuns.decrementAndGet()
        }
    }

    fun ensurePeriodic(context: Context) {
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            PERIODIC_NAME,
            ExistingPeriodicWorkPolicy.KEEP,
            PeriodicWorkRequestBuilder<SmsCaptureWorker>(15, TimeUnit.MINUTES)
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
                .build(),
        )
    }

    private fun schedule(context: Context, policy: ExistingWorkPolicy, source: SmsCaptureRequestSource) {
        val delayMs = smsCaptureInitialDelayMs(source)
        val diagnostic = captureDiagnosticRequest(source, delayMs)
        val request = createRequest(source, diagnostic?.data())
        WorkManager.getInstance(context).enqueueUniqueWork(NAME, policy, request)
    }

    internal fun createRequest(source: SmsCaptureRequestSource, diagnosticData: Data? = null) =
        OneTimeWorkRequestBuilder<SmsCaptureWorker>()
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
            .apply { smsCaptureInitialDelayMs(source).takeIf { it > 0 }?.let { setInitialDelay(it, TimeUnit.MILLISECONDS) } }
            .apply { if (diagnosticData != null) setInputData(diagnosticData) }
            .build()

    private fun captureDiagnosticRequest(source: SmsCaptureRequestSource, delayMs: Long): CaptureDiagnosticRequest? {
        if (!SyncDiagnostics.enabled) return null
        val parent = SyncDiagnostics.currentTraceId()
        val traceId = SyncDiagnostics.newTraceId()
        val enqueuedMs = SyncDiagnostics.nowMs()
        SyncDiagnostics.withTrace(traceId) {
            SyncDiagnostics.record(
                SyncTraceEvent.CAPTURE_ENQUEUE,
                SyncTraceField.PARENT_ID to parent,
                SyncTraceField.SOURCE to source.code,
                SyncTraceField.DELAY_MS to delayMs,
                SyncTraceField.ENQUEUED_MS to enqueuedMs,
            )
        }
        return CaptureDiagnosticRequest(traceId, SyncDiagnostics.currentSessionToken(), enqueuedMs, source.code)
    }

    internal const val DIAGNOSTIC_TRACE_ID = "peppy-sms-capture-trace"
    internal const val DIAGNOSTIC_ENQUEUED_MS = "peppy-sms-capture-enqueued-ms"
    internal const val DIAGNOSTIC_SESSION = "peppy-sms-capture-session"
    internal const val DIAGNOSTIC_SOURCE = "peppy-sms-capture-source"
}

internal enum class SmsCaptureRequestSource(val code: Long) { DEFAULT(0), OBSERVER(1), CONTINUATION(2), UNKNOWN(3) }

internal fun smsCaptureInitialDelayMs(source: SmsCaptureRequestSource): Long = when (source) {
    SmsCaptureRequestSource.OBSERVER -> 0
    SmsCaptureRequestSource.DEFAULT -> CAPTURE_DELAY_MS
    SmsCaptureRequestSource.CONTINUATION -> 0
    SmsCaptureRequestSource.UNKNOWN -> CAPTURE_DELAY_MS
}

internal fun interface PhoneReadCaptureRunner {
    fun run(context: Context): Boolean
}

internal object PhoneReadCaptureWork {
    @Volatile internal var runner = PhoneReadCaptureRunner { context ->
        NativeGateway.open(context)?.let { PhoneReadIngest.run(context, it) } ?: false
    }
    @Volatile internal var onApplied: (Context) -> Unit = { GatewayWork.enqueueAfterCapture(it, GatewayEnqueueCause.SMS_CAPTURE) }
    @Volatile internal var lastRunMs: Long? = null
    @Volatile internal var clockMs: () -> Long = System::currentTimeMillis

    fun shouldRun(continuationExpected: Boolean, nowMs: Long = clockMs()): Boolean {
        val lastRun = lastRunMs
        return !continuationExpected || lastRun == null || nowMs - lastRun >= PHONE_READ_MAX_DEFERRAL_MS
    }

    suspend fun run(context: Context): Boolean {
        val app = context.applicationContext
        lastRunMs = clockMs()
        val applied = try {
            runInterruptible { runner.run(app) }
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            false
        }
        if (!applied) return false
        try {
            onApplied(app)
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            // Sync scheduling is best effort; a later gateway or periodic wake uploads the read.
        }
        return true
    }
}

private const val CAPTURE_DELAY_MS = 15_000L
private const val PHONE_READ_MAX_DEFERRAL_MS = 60_000L

private data class CaptureDiagnosticRequest(val traceId: Long, val session: Long, val enqueuedMs: Long, val source: Long) {
    fun data(): Data = Data.Builder()
        .putLong(SmsCaptureWork.DIAGNOSTIC_TRACE_ID, traceId)
        .putLong(SmsCaptureWork.DIAGNOSTIC_SESSION, session)
        .putLong(SmsCaptureWork.DIAGNOSTIC_ENQUEUED_MS, enqueuedMs)
        .putLong(SmsCaptureWork.DIAGNOSTIC_SOURCE, source)
        .build()
}

class SmsCaptureWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val job = currentCoroutineContext()[kotlinx.coroutines.Job]
        val periodic = isPeriodic()
        SmsCaptureWork.serialized(oneTime = !periodic) {
            val consumedHints = SmsCaptureWork.takeHintCount()
            val diagnostic = if (SyncDiagnostics.enabled) captureDiagnosticInput() else null
            val traceId = diagnostic?.traceId ?: if (SyncDiagnostics.enabled) SyncDiagnostics.newTraceId() else 0L
            var succeeded = false
            var outcome = WORK_OUTCOME_THROW
            try {
                val runner = SmsCaptureWork.runner
                if (runner == null) {
                    if (diagnostic != null) SyncDiagnostics.withTrace(traceId) {
                        SyncDiagnostics.record(SyncTraceEvent.CAPTURE_RETRY, SyncTraceField.UNAVAILABLE to 1L)
                    }
                    outcome = WORK_OUTCOME_RETRY
                    return@serialized Result.retry()
                }
                val shouldYield = { SmsCaptureWork.hasPendingHint() || job?.isActive == false }
                val summary = if (diagnostic != null) {
                    SyncDiagnostics.withTrace(traceId) {
                        SyncDiagnostics.record(
                            SyncTraceEvent.CAPTURE_START,
                            SyncTraceField.ATTEMPT to runAttemptCount.toLong(),
                            SyncTraceField.SOURCE to diagnostic.source,
                            SyncTraceField.ENQUEUED_MS to (diagnostic.enqueuedMs ?: 0L),
                            SyncTraceField.COUNT to consumedHints.toLong(),
                            *(diagnostic.delayFields()),
                        )
                        runner.run(applicationContext, shouldYield)
                    }
                } else {
                    runner.run(applicationContext, shouldYield)
                }
                val continuationExpected =
                    (summary.more && !summary.providerError && !summary.coreError) || SmsCaptureWork.hasPendingHint()
                if (PhoneReadCaptureWork.shouldRun(continuationExpected)) {
                    PhoneReadCaptureWork.run(applicationContext)
                }
                if (diagnostic != null) {
                    SyncDiagnostics.withTrace(traceId) {
                        SyncDiagnostics.record(
                            SyncTraceEvent.CAPTURE_SUMMARY,
                            SyncTraceField.CAPTURED to summary.captured.toLong(),
                            SyncTraceField.PENDING to summary.pending.toLong(),
                            SyncTraceField.UNAVAILABLE to summary.unavailable.toLong(),
                            SyncTraceField.PAUSED to summary.paused.toLong(),
                            SyncTraceField.MORE to if (summary.more) 1 else 0,
                            SyncTraceField.PROVIDER_ERROR to if (summary.providerError) 1 else 0,
                            SyncTraceField.CORE_ERROR to if (summary.coreError) 1 else 0,
                            SyncTraceField.PROCESSED to summary.processed.toLong(),
                            SyncTraceField.ADVANCED to if (summary.advanced) 1 else 0,
                            SyncTraceField.BUDGET_EXHAUSTED to if (summary.budgetExhausted) 1 else 0,
                        )
                    }
                }
                // Provider and core failures retry with WorkManager's exponential backoff, never a tight append.
                if (summary.providerError || summary.coreError) {
                    if (diagnostic != null) SyncDiagnostics.withTrace(traceId) {
                        SyncDiagnostics.record(
                            SyncTraceEvent.CAPTURE_RETRY,
                            SyncTraceField.REASON to if (summary.providerError) SyncDiagnosticReason.PROVIDER_ERROR else SyncDiagnosticReason.CORE_ERROR,
                        )
                    }
                    outcome = WORK_OUTCOME_RETRY
                    return@serialized Result.retry()
                }
                // Reuse the hint's one-time pass only if it has not scanned yet; otherwise append.
                val followUp = summary.more || if (periodic) {
                    SmsCaptureWork.hasPendingHint() && !hasUnscannedOneTimeWork() && SmsCaptureWork.takeHint()
                } else SmsCaptureWork.takeHint()
                if (followUp) {
                    if (diagnostic != null) {
                        SyncDiagnostics.withTrace(traceId) {
                            SyncDiagnostics.record(
                                SyncTraceEvent.CAPTURE_CONTINUATION,
                                SyncTraceField.REASON to if (summary.more) SyncDiagnosticReason.MORE else SyncDiagnosticReason.HINT,
                            )
                            SmsCaptureWork.enqueueContinuation(applicationContext)
                        }
                    } else {
                        SmsCaptureWork.enqueueContinuation(applicationContext)
                    }
                }
                succeeded = true
                outcome = WORK_OUTCOME_SUCCESS
                Result.success()
            } finally {
                if (diagnostic != null) SyncDiagnostics.withTrace(traceId) {
                    SyncDiagnostics.record(SyncTraceEvent.CAPTURE_END, SyncTraceField.SUCCESS to if (succeeded) 1 else 0, SyncTraceField.OUTCOME to outcome)
                }
            }
        }
    }

    private suspend fun isPeriodic(): Boolean = try {
        WorkManager.getInstance(applicationContext).getWorkInfoByIdFlow(id).first()?.periodicityInfo != null
    } catch (error: CancellationException) {
        throw error
    } catch (_: Exception) {
        false
    }

    private suspend fun hasUnscannedOneTimeWork(): Boolean {
        if (SmsCaptureWork.hasWaitingOneTimeRun()) return true
        return try {
            withTimeoutOrNull(5_000L) {
                WorkManager.getInstance(applicationContext).getWorkInfosForUniqueWorkFlow(SmsCaptureWork.NAME)
                    .first().any { it.state == WorkInfo.State.ENQUEUED || it.state == WorkInfo.State.BLOCKED }
            } ?: false
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            false
        }
    }
}

private const val WORK_OUTCOME_SUCCESS = 1L
private const val WORK_OUTCOME_RETRY = 2L
private const val WORK_OUTCOME_THROW = 4L

private data class CaptureWorkerDiagnostic(val traceId: Long, val enqueuedMs: Long?, val source: Long, val unavailable: Boolean) {
    fun delayFields(): Array<Pair<SyncTraceField, Long>> = when {
        unavailable || enqueuedMs == null -> arrayOf(SyncTraceField.UNAVAILABLE to 1L)
        else -> {
            val delay = SyncDiagnostics.nowMs() - enqueuedMs
            if (delay < 0) arrayOf(SyncTraceField.UNAVAILABLE to 1L)
            else arrayOf(SyncTraceField.DELAY_MS to delay)
        }
    }
}

private fun SmsCaptureWorker.captureDiagnosticInput(): CaptureWorkerDiagnostic {
    val data = inputData
    val sameSession = data.keyValueMap.containsKey(SmsCaptureWork.DIAGNOSTIC_SESSION) &&
        data.getLong(SmsCaptureWork.DIAGNOSTIC_SESSION, 0L) == SyncDiagnostics.currentSessionToken()
    val hasTimestamp = data.keyValueMap.containsKey(SmsCaptureWork.DIAGNOSTIC_ENQUEUED_MS)
    val source = if (data.keyValueMap.containsKey(SmsCaptureWork.DIAGNOSTIC_SOURCE))
        data.getLong(SmsCaptureWork.DIAGNOSTIC_SOURCE, SmsCaptureRequestSource.UNKNOWN.code) else SmsCaptureRequestSource.UNKNOWN.code
    return CaptureWorkerDiagnostic(
        traceId = if (sameSession && data.keyValueMap.containsKey(SmsCaptureWork.DIAGNOSTIC_TRACE_ID)) data.getLong(SmsCaptureWork.DIAGNOSTIC_TRACE_ID, 0L).takeIf { it != 0L } ?: SyncDiagnostics.newTraceId() else SyncDiagnostics.newTraceId(),
        enqueuedMs = if (sameSession && hasTimestamp) data.getLong(SmsCaptureWork.DIAGNOSTIC_ENQUEUED_MS, 0L) else null,
        source = source,
        unavailable = !sameSession || !hasTimestamp,
    )
}

/**
 * Bounded provider acquisition. A caller obtains [SmsCapturePlan] from Rust; it must never persist
 * history baselines or completion in Android preferences.
 */
internal object SmsCapture {
    private const val PAGE = 50
    private const val RECHECK_LIMIT = 50
    private const val PASS_BUDGET_NANOS = 10_000_000_000L
    internal const val PROVIDER_SCOPE = "android-sms-provider"

    fun run(
        plan: SmsCapturePlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        nanoTime: () -> Long = System::nanoTime,
    ): SmsCaptureSummary = runInternal(plan, core, provider, nanoTime, recheckPending = true)

    /** Runs pending rechecks first, then lets the caller admit and bound the provider scan. */
    fun runAfterPendingRecheck(
        plan: SmsCapturePlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        prepareScan: (SmsCapturePlan) -> SmsCapturePlan,
        nanoTime: () -> Long = System::nanoTime,
    ): SmsCaptureSummary = runInternal(plan, core, provider, nanoTime, recheckPending = true, prepareScan = prepareScan)

    /** A multi-plan host invocation reconciles global pending rows exactly once. */
    fun runWithoutPendingRecheck(
        plan: SmsCapturePlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        nanoTime: () -> Long = System::nanoTime,
    ): SmsCaptureSummary = runInternal(plan, core, provider, nanoTime, recheckPending = false)

    /** Re-observes a bounded descending provider page without altering forward/history checkpoints. */
    fun reconcile(
        plan: SmsReconciliationPlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        nanoTime: () -> Long = System::nanoTime,
        deadlineNanos: Long? = null,
    ): SmsReconciliationResult {
        val deadline = deadlineNanos ?: nanoTime() + PASS_BUDGET_NANOS
        fun expired() = nanoTime() >= deadline
        return try {
            val page = provider.descendingPage(plan.cursor?.takeIf { it > 0 }, plan.upperBound, plan.floor, PAGE)
            var result = SmsCaptureSummary(rowsQueried = page.records.size)
            var cursor = plan.cursor
            val historyBound = plan.historyUpperBound ?: plan.floor
            for (row in page.records) {
                if (expired()) return SmsReconciliationResult(result.copy(more = true, budgetExhausted = true), cursor, false)
                val imported = historyBound != null && row.id <= historyBound
                val outcome = process(core, row, plan.sourceGeneration, imported, existing = null)
                result = merge(result, outcome.summary()).copy(processed = result.processed + 1)
                if (outcome.coreError || outcome.providerError || !outcome.providerDurable) return SmsReconciliationResult(result, cursor, false)
                cursor = row.id
                result = result.copy(advanced = true)
            }
            val exhausted = page.records.size < PAGE
            SmsReconciliationResult(result.copy(more = result.more || !exhausted), cursor, exhausted)
        } catch (_: SmsProviderException) {
            SmsReconciliationResult(SmsCaptureSummary(more = true, providerError = true), plan.cursor, false)
        } catch (_: Exception) {
            SmsReconciliationResult(SmsCaptureSummary(coreError = true), plan.cursor, false)
        }
    }

    /** Captures one descending live-gap page without using the ordinary scan checkpoint. */
    fun captureLiveGap(
        plan: SmsLiveGapPlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        nanoTime: () -> Long = System::nanoTime,
        deadlineNanos: Long? = null,
    ): SmsLiveGapResult {
        val deadline = deadlineNanos ?: nanoTime() + PASS_BUDGET_NANOS
        return try {
            val page = provider.descendingPage(plan.cursor, plan.upperBound, plan.floor, PAGE)
            var result = SmsCaptureSummary(rowsQueried = page.records.size, scanObservations = page.records.size)
            var lastDurableId: Long? = null
            for (row in page.records) {
                if (nanoTime() >= deadline) return SmsLiveGapResult(result.copy(more = true, budgetExhausted = true), lastDurableId, false)
                val outcome = process(core, row, plan.sourceGeneration, imported = false, existing = null)
                result = merge(result, outcome.summary()).copy(processed = result.processed + 1)
                if (!outcome.providerDurable) return SmsLiveGapResult(result, lastDurableId, false)
                lastDurableId = row.id
                result = result.copy(advanced = true)
            }
            val exhausted = page.records.size < PAGE
            SmsLiveGapResult(result.copy(more = !exhausted), lastDurableId, exhausted)
        } catch (_: SmsProviderException) {
            SmsLiveGapResult(SmsCaptureSummary(more = true, providerError = true), null, false)
        } catch (_: Exception) {
            SmsLiveGapResult(SmsCaptureSummary(coreError = true), null, false)
        }
    }

    private fun runInternal(
        plan: SmsCapturePlan,
        core: SmsCaptureCore,
        provider: SmsCaptureProvider,
        nanoTime: () -> Long,
        recheckPending: Boolean,
        prepareScan: (SmsCapturePlan) -> SmsCapturePlan = { it },
    ): SmsCaptureSummary {
        val deadline = nanoTime() + PASS_BUDGET_NANOS
        fun expired() = nanoTime() >= deadline
        return try {
            val rechecked = if (recheckPending) {
                captureTimed(SyncDiagnosticStage.SMS_RECHECK) {
                    recheckPending(plan.pendingRecheckCursor, core, provider, ::expired)
                }.also { captureProgress(SyncDiagnosticStage.SMS_RECHECK, it) }
            } else SmsCaptureSummary()
            val preparedPlan = prepareScan(plan)
            val budgetExpired = expired()
            when {
                // A capacity-paused history plan still lets the pending queue drain above.
                preparedPlan.paused -> rechecked.copy(
                    paused = rechecked.paused + 1,
                    more = rechecked.more || budgetExpired,
                    budgetExhausted = rechecked.budgetExhausted || budgetExpired,
                )
                budgetExpired || preparedPlan.historyComplete || rechecked.coreError || rechecked.providerError -> rechecked.copy(
                    more = rechecked.more || budgetExpired,
                    budgetExhausted = rechecked.budgetExhausted || budgetExpired,
                )
                else -> {
                    val stage = if (preparedPlan.imported) SyncDiagnosticStage.SMS_HISTORY else SyncDiagnosticStage.SMS_LIVE
                    val scanned = captureTimed(stage) {
                        scan(preparedPlan, core, provider, ::expired)
                    }
                    captureProgress(stage, scanned)
                    merge(rechecked, scanned)
                }
            }
        } catch (_: SmsProviderException) {
            // A permission/provider error is visible to scheduling/status rather than a false completion.
            SmsCaptureSummary(more = true, providerError = true, pendingRecheckCursor = plan.pendingRecheckCursor)
        } catch (_: Exception) {
            // A core checkpoint/state write failed: retry with backoff, never report a provider outage.
            SmsCaptureSummary(coreError = true, pendingRecheckCursor = plan.pendingRecheckCursor)
        }
    }

    private fun recheckPending(cursor: String?, core: SmsCaptureCore, provider: SmsCaptureProvider, expired: () -> Boolean): SmsCaptureSummary {
        val page = core.acquisitions(cursor, RECHECK_LIMIT)
        var result = SmsCaptureSummary()
        // Rust owns the cursor and rotates its durable ordering, including backlogs larger than one page.
        for (acquisition in page) {
            // The cursor only passes a row once it was actually rechecked, so a failed read or
            // core call retries that same row next time instead of waiting for a full wrap.
            val previous = result.pendingRecheckCursor ?: cursor
            if (expired()) return result.copy(more = true, pendingRecheckCursor = previous, budgetExhausted = true)
            if (acquisition.state != SmsAcquisitionState.PENDING) {
                result = result.copy(processed = result.processed + 1, advanced = true, pendingRecheckCursor = acquisition.id)
                continue
            }
            val providerId = acquisition.input.providerMessageId.toLongOrNull()
            if (providerId == null) {
                result = merge(result, unavailable(core, acquisition, "provider_id_invalid").summary()).copy(
                    processed = result.processed + 1,
                    advanced = true,
                    pendingRecheckCursor = acquisition.id,
                )
                continue
            }
            val row = try {
                provider.read(providerId)
            } catch (_: SmsProviderException) {
                return result.copy(more = true, providerError = true, pendingRecheckCursor = previous)
            }
            val outcome = if (row == null) unavailable(core, acquisition, "provider_row_missing") else process(core, row, acquisition.input.sourceGeneration, acquisition.input.imported, acquisition)
            result = merge(result, outcome.summary()).copy(
                processed = result.processed + 1,
                rowsQueried = result.rowsQueried + 1,
            )
            if (outcome.coreError) return result.copy(pendingRecheckCursor = previous)
            result = result.copy(advanced = true, pendingRecheckCursor = acquisition.id)
        }
        return result
    }

    private fun scan(plan: SmsCapturePlan, core: SmsCaptureCore, provider: SmsCaptureProvider, expired: () -> Boolean): SmsCaptureSummary {
        val descending = plan.imported && plan.descending
        var remaining = if (plan.imported) plan.budget.coerceIn(1, 200) else PAGE
        var cursor = plan.checkpoint
        var result = SmsCaptureSummary()
        var checkpointBlocked = false
        var historyExhausted = false
        var liveHasMore = false
        while (remaining > 0 && !checkpointBlocked) {
            if (expired()) return result.copy(more = true, budgetExhausted = true)
            val pageLimit = minOf(PAGE, remaining)
            val page = if (descending) {
                provider.descendingPage(cursor, requireNotNull(plan.historyUpperBound), plan.historyFloor, pageLimit)
            } else {
                provider.page(requireNotNull(cursor), pageLimit)
            }
            result = result.copy(
                rowsQueried = result.rowsQueried + page.records.size,
                scanObservations = result.scanObservations + page.records.size,
            )
            for (row in page.records) {
                if (plan.historyUpperBound != null && row.id > plan.historyUpperBound) {
                    historyExhausted = plan.imported
                    break
                }
                if (expired()) return result.copy(more = true, budgetExhausted = true)
                val outcome = process(core, row, plan.sourceGeneration, plan.imported, null)
                result = merge(result, outcome.summary()).copy(processed = result.processed + 1)
                if (!outcome.providerDurable) {
                    checkpointBlocked = true
                    break
                }
                core.setCheckpoint(plan.sourceGeneration, plan.subscriptionId, plan.imported, row.id.toString())
                cursor = row.id
                remaining--
                result = result.copy(advanced = true)
            }
            if (checkpointBlocked || historyExhausted) break
            if (page.records.size < pageLimit) {
                historyExhausted = plan.imported
                break
            }
            if (!plan.imported) {
                liveHasMore = page.records.size == pageLimit
                break
            }
        }
        if (plan.imported && !checkpointBlocked && !historyExhausted && remaining == 0) {
            if (expired()) return result.copy(more = true, budgetExhausted = true)
            // A provider may cap a requested 100/200-row page at 50. Probe only for completion;
            // never process a row beyond core's admission budget in this pass.
            val probe = if (descending) {
                provider.descendingPage(cursor, requireNotNull(plan.historyUpperBound), plan.historyFloor, 1)
            } else {
                provider.page(requireNotNull(cursor), 1)
            }
            result = result.copy(
                rowsQueried = result.rowsQueried + probe.records.size,
                scanObservations = result.scanObservations + probe.records.size,
            )
            historyExhausted = probe.records.isEmpty() || (!descending && probe.records.first().id > requireNotNull(plan.historyUpperBound))
        }
        return result.copy(
            // History admission is durable in core. Do not append another immediate worker pass
            // that would consume older pages beyond that admission; periodic/observer work resumes it.
            more = result.more || (!checkpointBlocked && if (plan.imported) {
                plan.allowHistoryContinuation && !historyExhausted
            } else {
                liveHasMore
            }),
            historyExhausted = historyExhausted,
        )
    }

    private fun process(core: SmsCaptureCore, row: SmsProviderRecord, sourceGeneration: String, imported: Boolean, existing: SmsAcquisition?): Outcome {
        if (existing != null) {
            val refreshedSource = input(row, existing.input.sourceGeneration, existing.input.imported)
            if (row.id.toString() != existing.input.providerMessageId ||
                refreshedSource.subscriptionId != existing.input.subscriptionId ||
                refreshedSource.providerThreadId != existing.input.providerThreadId
            ) {
                return unavailable(core, existing, "provider_source_changed")
            }
        }
        // Router identity is provider evidence: SMS type, row/thread IDs, date, and address.
        if (core.providerRouter.route(row.id, row.threadId, row.type ?: 0, row.dateMs, listOfNotNull(row.address)) == ProviderAcquisitionRoute.SKIP) {
            return Outcome(providerDurable = true)
        }
        val acquisition = try {
            // Re-beginning refreshes mutable fields of the same immutable evidence; changed
            // evidence (for example a failed send retried with a new date) supersedes the old row.
            core.begin(input(row, existing?.input?.sourceGeneration ?: sourceGeneration, existing?.input?.imported ?: imported))
        } catch (_: SmsCaptureCapacityException) {
            return Outcome(providerDurable = false, paused = 1)
        } catch (_: Exception) {
            return Outcome(providerDurable = false, coreError = true)
        }
        when (acquisition.state) {
            SmsAcquisitionState.COMPLETE -> return Outcome(providerDurable = true)
            SmsAcquisitionState.PAUSED -> return Outcome(providerDurable = true, paused = 1)
            // Core-owned terminal state (unrepresentable row or ambiguous reconciliation).
            SmsAcquisitionState.UNAVAILABLE -> return Outcome(providerDurable = true, unavailable = 1)
            SmsAcquisitionState.PENDING -> {}
        }
        when (row.type) {
            OUTBOX, QUEUED -> return pending(core, acquisition, "provider_box_pending")
            // Not messages yet, but they may still be sent: rechecked without counting as backlog.
            DRAFT -> return pending(core, acquisition, REASON_DRAFT)
            FAILED -> return pending(core, acquisition, REASON_FAILED)
            INBOX, SENT -> {}
            else -> return unavailable(core, acquisition, "provider_type_unavailable")
        }
        if (row.body == null) return unavailable(core, acquisition, "provider_body_missing")
        return try {
            when (core.complete(acquisition.id)) {
                SmsCompletion.CAPTURED -> Outcome(providerDurable = true, captured = 1)
                SmsCompletion.DUPLICATE -> Outcome(providerDurable = true)
                SmsCompletion.UNAVAILABLE -> Outcome(providerDurable = true, unavailable = 1)
            }
        } catch (_: Exception) {
            // Durable and still pending: the recheck retries it after WorkManager backoff.
            Outcome(providerDurable = true, pending = 1, coreError = true)
        }
    }

    private fun pending(core: SmsCaptureCore, acquisition: SmsAcquisition, reason: String): Outcome = try {
        core.setState(acquisition.id, SmsAcquisitionState.PENDING, reason)
        Outcome(providerDurable = true, pending = 1)
    } catch (_: Exception) {
        Outcome(providerDurable = true, pending = 1, coreError = true)
    }

    private fun input(row: SmsProviderRecord, sourceGeneration: String, imported: Boolean): SmsAcquisitionInput {
        // A missing subscription is source evidence, not a routing decision. Keeping it in this
        // non-routable namespace lets the durable core advance the provider checkpoint.
        val subscription = row.subscriptionId?.let(SimRoutes::routeId) ?: UNKNOWN_SUBSCRIPTION
        val incoming = row.type == INBOX
        return SmsAcquisitionInput(
            sourceGeneration, subscription, row.id.toString(), row.threadId?.toString(),
            incoming, row.address, if (incoming) emptyList() else listOfNotNull(row.address), row.body.orEmpty(), imported,
            row.dateMs, row.dateSentMs, row.creator, row.read, sourceRowFingerprint(row),
            broadcastId = if (incoming) broadcastId(row) else null,
        )
    }

    /** The identity [IncomingCapture] gave the same message: sender, SMSC time and full text. */
    private fun broadcastId(row: SmsProviderRecord): String? {
        val address = row.address ?: return null
        val smsc = row.dateSentMs ?: return null
        val body = row.body ?: return null
        return IncomingCapture.broadcastId(address, smsc, body)
    }

    /** Immutable provider evidence: excludes box/status/body/date_sent fields that may settle in place. */
    internal fun sourceRowFingerprint(row: SmsProviderRecord): String {
        val digest = java.security.MessageDigest.getInstance("SHA-256")
        fun field(value: String?) {
            val bytes = (value ?: "<null>").toByteArray(Charsets.UTF_8)
            digest.update(java.nio.ByteBuffer.allocate(Int.SIZE_BYTES).putInt(bytes.size).array())
            digest.update(bytes)
        }
        field("android-sms-row-v1")
        field(row.id.toString())
        field(row.threadId?.toString())
        field(row.dateMs?.toString())
        field(row.address?.trim()?.lowercase()?.filterNot(Char::isWhitespace))
        field(row.creator)
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    private fun unavailable(core: SmsCaptureCore, acquisition: SmsAcquisition, reason: String): Outcome = try {
        core.setState(acquisition.id, SmsAcquisitionState.UNAVAILABLE, reason)
        Outcome(providerDurable = true, unavailable = 1)
    } catch (_: Exception) {
        Outcome(providerDurable = true, coreError = true)
    }

    private fun merge(left: SmsCaptureSummary, right: SmsCaptureSummary) = mergeSmsCaptureSummaries(left, right)

    private data class Outcome(val providerDurable: Boolean, val captured: Int = 0, val pending: Int = 0, val unavailable: Int = 0, val paused: Int = 0, val providerError: Boolean = false, val coreError: Boolean = false) {
        fun summary() = SmsCaptureSummary(captured, pending, unavailable, paused, providerError = providerError, coreError = coreError)
    }
    private const val INBOX = 1
    private const val SENT = 2
    private const val DRAFT = 3
    private const val OUTBOX = 4
    private const val FAILED = 5
    private const val QUEUED = 6
    internal const val UNKNOWN_SUBSCRIPTION = "android-sms-unknown-subscription"
    /** Core reason codes (`SMS_REASON_DRAFT`/`SMS_REASON_FAILED`): rechecked, not reported as backlog. */
    internal const val REASON_DRAFT = "provider_box_draft"
    internal const val REASON_FAILED = "provider_box_failed"
}
