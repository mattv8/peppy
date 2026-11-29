package dev.peppy.mobile.diagnostics

import android.os.Debug
import android.os.SystemClock
import androidx.annotation.VisibleForTesting
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicLong

internal enum class SyncTraceEvent(val code: Long) {
    OBSERVER_HINT(1), OBSERVER_DISPATCH(2), CAPTURE_ENQUEUE(3), CAPTURE_START(4), CAPTURE_END(5), CAPTURE_RETRY(6), CAPTURE_CONTINUATION(7), CAPTURE_PLAN(8), CAPTURE_SUMMARY(9), PROVIDER_QUERY(10), NATIVE_OPEN(11), GATEWAY_ENQUEUE(12), GATEWAY_START(13), GATEWAY_END(14), GATEWAY_PHASE(15), HTTP_REQUEST(16), OUTBOX_ACK(17), CAPTURE_PROGRESS(18), NATIVE_CALL(19), GATEWAY_PROGRESS(20), CONTACT_PROGRESS(21), SOCKET_STATE(22), NOTIFICATION_PROGRESS(23), DIAGNOSTIC_STATE(24), MMS_CAPTURE_PASS(25), PHONE_READ_PASS(26), GM_LINK(27), RCS_SWEEP(28), LIVE_TYPING(29), NOTIFICATION_MARK_READ_PASS(30),
}

internal enum class SyncTraceField(val code: Long) {
    TRACE_ID(1), PARENT_ID(2), ENQUEUED_MS(3), DELAY_MS(4), ATTEMPT(5), DURATION_MS(6), CPU_MS(7), SUCCESS(8), SOURCE(9), CAPTURED(10), PENDING(11), UNAVAILABLE(12), PAUSED(13), MORE(14), PROVIDER_ERROR(15), CORE_ERROR(16), IMPORTED(17), ROWS(18), COUNT(19), PHASE(20), METHOD(21), ROUTE(22), STATUS(23), REQUEST_BYTES(24), RESPONSE_BYTES(25), COLD(26), OUTCOME(28), REASON(29), PROCESSED(30), ADVANCED(31), WRAPPED(32), BUDGET_EXHAUSTED(33), DROPPED(34), ENABLED(35), STAGE(36), REMAINING(37), BACKFILL_PENDING(38), READY(39), PROVIDER_READS(40), PROVIDER_FAILURES(41), PAGE_QUERIES(42), PROVIDER_DURATION_MS(43), PROVIDER_CPU_MS(44), PROVIDER_FAILURE_HIGH_WATER_PAGE(45), PROVIDER_FAILURE_ROW_READ(46), PROVIDER_FAILURE_PART_TEXT_READ(47), PROVIDER_FAILURE_PART_COPY(48), PROVIDER_FAILURE_SECURITY(49), PROVIDER_FAILURE_IO(50), PROVIDER_FAILURE_STATE_ARGUMENT(51), PROVIDER_FAILURE_OTHER(52), RECHECK_VERIFIED(53), RECHECK_PROGRESS(54), RECHECK_AWAITING_PROVIDER(55), RECHECK_UNCHANGED_UNAVAILABLE(56), RECHECK_UNCHANGED_PART_UNAVAILABLE(57), RECHECK_TRANSIENT_FAILURE(58), RECHECK_PROVIDER_CHANGED(59), PROVIDER_FAILURE_PROVIDER(60), RECHECK_FEEDBACK_FAILED(61), RECHECK_IDENTITY_MISMATCH(62), PAUSE(63), MARK_READ_ATTEMPTED(64), MARK_READ_SENT(65), MARK_READ_CANCELED(66), MARK_READ_FAILED(67),
}

internal object SyncDiagnosticStage { const val SMS_LIVE = 1L; const val SMS_HISTORY = 2L; const val SMS_RECHECK = 3L; const val SMS_RECONCILIATION = 4L; const val MMS = 5L; const val GATEWAY = 6L; const val CONTACT_FULL = 7L; const val CONTACT_INCREMENTAL = 8L; const val SOCKET = 9L; const val NOTIFICATION = 10L }
internal object SyncDiagnosticReason { const val UNKNOWN = 0L; const val MORE = 1L; const val HINT = 2L; const val BUDGET = 3L; const val PROVIDER_ERROR = 4L; const val CORE_ERROR = 5L; const val COMPLETE = 6L; const val CONNECTED = 7L; const val RECONNECTING = 8L; const val LOCKED = 9L; const val RCS_PROVIDER_ALERT = 10L; const val RCS_PROVIDER_ROUTE_ERROR = 11L; const val RCS_PROVIDER_PRE_PROOF = 12L; const val RCS_PROVIDER_GUARD_BAND = 13L }

/** Runtime-opt-in, fixed-vocabulary timing telemetry. Values are numeric to prevent content logging. */
internal object SyncDiagnostics {
    private data class Configuration(
        val enabled: Boolean,
        val clock: () -> Long,
        val cpuMs: () -> Long,
        val sink: (String) -> Unit,
        val sessionToken: Long?,
        val recordingThread: Thread?,
    )

    private val trace = ThreadLocal<Long>()
    private val sequence = AtomicLong(1)
    @Volatile private var session = 0L
    @Volatile private var configuration = Configuration(
        enabled = false,
        clock = SystemClock::elapsedRealtime,
        cpuMs = { Debug.threadCpuTimeNanos() / NANOS_PER_MILLISECOND },
        sink = {},
        sessionToken = null,
        recordingThread = null,
    )

    private fun Configuration.acceptsCurrentThread(): Boolean =
        enabled && (recordingThread == null || recordingThread === Thread.currentThread())

    val enabled: Boolean get() = configuration.acceptsCurrentThread()

    internal fun configureRuntime(enabled: Boolean, sink: (String) -> Unit) {
        val current = configuration
        configuration = current.copy(enabled = enabled, sink = sink, sessionToken = null, recordingThread = null)
    }

    fun nowMs(): Long {
        val current = configuration
        return if (current.acceptsCurrentThread()) current.clock() else 0L
    }

    fun newTraceId(): Long = if (enabled) sequence.getAndIncrement() else 0L

    fun currentTraceId(): Long = if (enabled) trace.get() ?: 0L else 0L

    /** Process-local token; persisted work must compare it before using elapsed-time metadata. */
    fun currentSessionToken(): Long {
        val current = configuration
        return if (current.acceptsCurrentThread()) current.sessionToken ?: sessionToken() else 0L
    }

    fun record(event: SyncTraceEvent, vararg fields: Pair<SyncTraceField, Long>) {
        val current = configuration
        if (!current.acceptsCurrentThread()) return
        try {
            val payload = buildString {
                append("event=").append(event.code)
                append(" session=").append(current.sessionToken ?: sessionToken())
                append(" timestamp_ms=").append(current.clock())
                append(" trace=").append(trace.get() ?: 0L)
                fields.forEach { (field, value) -> append(' ').append(field.code).append('=').append(value) }
            }
            current.sink(payload)
        } catch (_: Exception) {
            // Diagnostics must not affect capture or upload outcomes.
        }
    }

    fun <T> withTrace(traceId: Long, block: () -> T): T {
        if (!enabled) return block()
        val previous = trace.get()
        trace.set(traceId)
        return try {
            block()
        } finally {
            if (previous == null) trace.remove() else trace.set(previous)
        }
    }

    fun <T> measure(event: SyncTraceEvent, block: () -> T): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = current.clock()
        val startCpu = current.cpuMs()
        return try {
            block().also { record(event, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to 1) }
        } catch (error: Throwable) {
            record(event, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to 0)
            throw error
        }
    }

    internal fun <T> measurePhase(phase: Long, errorKind: (Throwable) -> Long = { 0 }, block: () -> T): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = current.clock(); val startCpu = current.cpuMs()
        return try {
            block().also { record(SyncTraceEvent.GATEWAY_PHASE, SyncTraceField.PHASE to phase, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to 1) }
        } catch (error: Throwable) {
            record(SyncTraceEvent.GATEWAY_PHASE, SyncTraceField.PHASE to phase, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to 0, SyncTraceField.CORE_ERROR to errorKind(error))
            throw error
        }
    }

    internal fun <T> measureStage(event: SyncTraceEvent, stage: Long, block: () -> T): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = runCatching(current.clock).getOrNull()
        val startCpu = runCatching(current.cpuMs).getOrNull()
        return try {
            block().also { recordStageMeasurement(event, stage, start, startCpu, succeeded = true, current) }
        } catch (error: Throwable) {
            recordStageMeasurement(event, stage, start, startCpu, succeeded = false, current)
            throw error
        }
    }

    /** Records timing in finally, preserving a capture failure exactly as it was observed. */
    internal fun <T> measureWithFields(
        event: SyncTraceEvent,
        fields: () -> Array<Pair<SyncTraceField, Long>>,
        block: () -> T,
    ): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = runCatching(current.clock).getOrNull()
        val startCpu = runCatching(current.cpuMs).getOrNull()
        var succeeded = false
        return try {
            block().also { succeeded = true }
        } finally {
            if (start != null && startCpu != null) {
                runCatching {
                    record(
                        event,
                        SyncTraceField.DURATION_MS to (current.clock() - start),
                        SyncTraceField.CPU_MS to (current.cpuMs() - startCpu),
                        SyncTraceField.SUCCESS to if (succeeded) 1 else 0,
                        *fields(),
                    )
                }
            }
        }
    }

    /** Accumulates provider timing without emitting a record for each provider operation. */
    internal fun <T> measureProvider(onMeasured: (durationMs: Long, cpuMs: Long) -> Unit, block: () -> T): T =
        measureAccumulated(onMeasured, block)

    internal fun <T> measureAccumulated(onMeasured: (durationMs: Long, cpuMs: Long) -> Unit, block: () -> T): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = runCatching(current.clock).getOrNull()
        val startCpu = runCatching(current.cpuMs).getOrNull()
        return try {
            block()
        } finally {
            if (start != null && startCpu != null) {
                runCatching { onMeasured(current.clock() - start, current.cpuMs() - startCpu) }
            }
        }
    }

    private fun recordStageMeasurement(
        event: SyncTraceEvent,
        stage: Long,
        start: Long?,
        startCpu: Long?,
        succeeded: Boolean,
        current: Configuration,
    ) {
        if (start == null || startCpu == null) return
        runCatching {
            val duration = current.clock() - start
            val cpu = current.cpuMs() - startCpu
            record(event, SyncTraceField.STAGE to stage, SyncTraceField.DURATION_MS to duration, SyncTraceField.CPU_MS to cpu, SyncTraceField.SUCCESS to if (succeeded) 1 else 0)
        }
    }

    internal fun <T> measureNativeOpen(cold: Boolean, succeeded: (T) -> Boolean = { true }, block: () -> T): T {
        val current = configuration
        if (!current.acceptsCurrentThread()) return block()
        val start = current.clock(); val startCpu = current.cpuMs()
        return try {
            block().also { result ->
                if (cold || !succeeded(result)) record(SyncTraceEvent.NATIVE_OPEN, SyncTraceField.COLD to if (cold) 1 else 0, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to if (succeeded(result)) 1 else 0)
            }
        } catch (error: Throwable) {
            record(SyncTraceEvent.NATIVE_OPEN, SyncTraceField.COLD to if (cold) 1 else 0, SyncTraceField.DURATION_MS to (current.clock() - start), SyncTraceField.CPU_MS to (current.cpuMs() - startCpu), SyncTraceField.SUCCESS to 0)
            throw error
        }
    }

    /** @param recordingThread confines a synchronous test sink and timing reads to its installing thread by default; pass null only for tests that intentionally observe worker threads. Production never sets it. */
    @VisibleForTesting
    internal fun <T> withTestConfiguration(enabled: Boolean, clock: () -> Long, cpuMs: () -> Long, sink: (String) -> Unit, sessionToken: Long = 1L, recordingThread: Thread? = Thread.currentThread(), block: () -> T): T {
        val previous = configuration
        configuration = Configuration(enabled, clock, cpuMs, sink, sessionToken, recordingThread)
        return try { block() } finally { configuration = previous; trace.remove() }
    }

    private fun sessionToken(): Long {
        if (session != 0L) return session
        synchronized(this) {
            if (session == 0L) session = SecureRandom().nextLong().and(Long.MAX_VALUE).coerceAtLeast(1)
            return session
        }
    }

    private const val NANOS_PER_MILLISECOND = 1_000_000L
}
