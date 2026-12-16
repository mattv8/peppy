package dev.peppy.mobile.diagnostics

import android.net.TrafficStats
import android.os.Process
import android.os.SystemClock
import android.system.Os
import android.system.OsConstants
import java.io.File
import java.util.concurrent.atomic.AtomicLongArray

/** Every system value the rollup reads. A failed or unsupported read returns -1 or null; none may throw. */
internal interface RollupSystemSource {
    fun uptimeMs(): Long
    fun processCpuMs(): Long
    fun uidRxBytes(): Long
    fun uidTxBytes(): Long
    fun mainThreadId(): Long
    fun clockTicksPerSecond(): Long
    /** Raw `/proc/self/task/<tid>/stat` lines, or null when the task listing cannot be read. */
    fun taskStatLines(): List<String>?
}

internal object AndroidRollupSource : RollupSystemSource {
    override fun uptimeMs(): Long = readOrUnknown { SystemClock.uptimeMillis() }
    override fun processCpuMs(): Long = readOrUnknown { Process.getElapsedCpuTime() }
    override fun uidRxBytes(): Long = readOrUnknown { TrafficStats.getUidRxBytes(Process.myUid()) }
    override fun uidTxBytes(): Long = readOrUnknown { TrafficStats.getUidTxBytes(Process.myUid()) }
    override fun mainThreadId(): Long = Process.myPid().toLong()
    override fun clockTicksPerSecond(): Long = readOrUnknown { Os.sysconf(OsConstants._SC_CLK_TCK) }
    override fun taskStatLines(): List<String>? = runCatching {
        File(TASK_DIRECTORY).listFiles()?.mapNotNull { task -> runCatching { File(task, "stat").readText() }.getOrNull() }
    }.getOrNull()

    private const val TASK_DIRECTORY = "/proc/self/task"

    private inline fun readOrUnknown(read: () -> Long): Long = runCatching(read).getOrDefault(DiagnosticsRollup.ROLLUP_UNKNOWN)
}

/** Thread-group codes of spec table 5.4, and the `/proc/self/task` stat parser. */
internal object RollupThreads {
    const val MAIN = 1L
    const val OTHER = 10L
    const val GROUP_COUNT = 10

    /** The stat line's fields after the comm start at field 3 (state): utime is field 14 and stime field 15. */
    private const val UTIME_INDEX = 11
    private const val STIME_INDEX = 12

    private val prefixGroups = listOf(
        "DefaultDispatch" to 2L,
        "peppy-notificat" to 3L,
        "OkHttp" to 4L,
        "Okio" to 4L,
        "pool-" to 5L,
        "Thread-" to 6L,
        "HeapTaskDaemon" to 7L,
        "Jit thread pool" to 7L,
        "FinalizerDaemon" to 7L,
        "ReferenceQueueD" to 7L,
        "Signal Catcher" to 7L,
        "binder:" to 8L,
        "WM.task-" to 9L,
        "androidx.work-" to 9L,
    )

    fun group(tid: Long, comm: String, mainThreadId: Long): Long {
        if (tid == mainThreadId) return MAIN
        return prefixGroups.firstOrNull { comm.startsWith(it.first) }?.second ?: OTHER
    }

    /** The comm may hold spaces and parentheses, so it runs from the first '(' to the last ')'. */
    fun parse(stat: String): TaskStat? {
        val open = stat.indexOf('(')
        val close = stat.lastIndexOf(')')
        if (open < 0 || close < open) return null
        val tid = stat.substring(0, open).trim().toLongOrNull() ?: return null
        val fields = stat.substring(close + 1).trim().split(' ')
        val utime = fields.getOrNull(UTIME_INDEX)?.toLongOrNull() ?: return null
        val stime = fields.getOrNull(STIME_INDEX)?.toLongOrNull() ?: return null
        return TaskStat(tid, stat.substring(open + 1, close), utime + stime)
    }

    data class TaskStat(val tid: Long, val comm: String, val ticks: Long)
}

/**
 * Counters and window samples for one recording configuration. [count] runs on any thread and only increments
 * counters. Every other method runs on the log's owner thread and returns the summary lines to write; this class
 * never writes, schedules or hands work off.
 */
internal class DiagnosticsRollup(
    private val clock: () -> Long,
    private val source: RollupSystemSource,
    private val sessionToken: Long,
) {
    /** Counts per key slot. Keys index the arrays directly; anything outside the range lands in the overflow slot. */
    private class CounterKind(
        val code: Long,
        slotCount: Int,
        val firstField: SyncTraceField? = null,
        val secondField: SyncTraceField? = null,
    ) {
        val overflowSlot = slotCount - 1
        val count = AtomicLongArray(slotCount)
        val first = AtomicLongArray(slotCount)
        val second = AtomicLongArray(slotCount)

        fun add(key: Long, countDelta: Long, firstDelta: Long = 0L, secondDelta: Long = 0L) {
            val slot = if (key in 0L until overflowSlot.toLong()) key.toInt() else overflowSlot
            count.addAndGet(slot, countDelta)
            first.addAndGet(slot, firstDelta)
            second.addAndGet(slot, secondDelta)
        }
    }

    private class ThreadTicks(val group: Long, val ticks: Long)

    private class Snapshot(
        val uptimeMs: Long,
        val processCpuMs: Long,
        val rxBytes: Long,
        val txBytes: Long,
        val accepted: Long,
        val dropped: Long,
        val threads: Map<Long, ThreadTicks>?,
    )

    private val enqueueCause = CounterKind(KIND_ENQUEUE_CAUSE, SMALL_KEY_SLOTS)
    private val httpRoute = CounterKind(KIND_HTTP_ROUTE, SMALL_KEY_SLOTS, SyncTraceField.REQUEST_BYTES, SyncTraceField.RESPONSE_BYTES)
    private val gmLinkReason = CounterKind(KIND_GM_LINK_REASON, GM_LINK_SLOTS)
    private val gatewayPhase = CounterKind(KIND_GATEWAY_PHASE, SMALL_KEY_SLOTS, SyncTraceField.DURATION_MS, SyncTraceField.CPU_MS)
    private val countedKinds = listOf(enqueueCause, httpRoute, gmLinkReason, gatewayPhase)

    /** Owner thread only: start of the open window, or [ROLLUP_UNSET] until [startOnOwner]. */
    private var windowStartMs = ROLLUP_UNSET

    /** Owner thread only: the snapshot the next window's deltas are taken against. */
    private var previous: Snapshot? = null
    private var lastThreadSampleMs = ROLLUP_UNSET

    /** Any thread: counts one record. Called from [SyncDiagnostics.record] before the sink, so dropped records still count. */
    fun count(event: SyncTraceEvent, fields: Array<out Pair<SyncTraceField, Long>>) {
        when (event) {
            SyncTraceEvent.GATEWAY_ENQUEUE -> enqueueCause.add(fieldValue(fields, SyncTraceField.REASON), 1L)
            SyncTraceEvent.HTTP_REQUEST -> httpRoute.add(
                fieldValue(fields, SyncTraceField.ROUTE),
                1L,
                fieldValue(fields, SyncTraceField.REQUEST_BYTES),
                fieldValue(fields, SyncTraceField.RESPONSE_BYTES),
            )
            SyncTraceEvent.GM_LINK -> gmLinkReason.add(fieldValue(fields, SyncTraceField.REASON), fieldValue(fields, SyncTraceField.COUNT, default = 1L))
            SyncTraceEvent.GATEWAY_PHASE -> gatewayPhase.add(
                fieldValue(fields, SyncTraceField.PHASE),
                1L,
                fieldValue(fields, SyncTraceField.DURATION_MS),
                fieldValue(fields, SyncTraceField.CPU_MS),
            )
            else -> Unit
        }
    }

    /** Owner thread: opens a window now and discards the counts taken before it. Used when recording starts and after clear. */
    fun startOnOwner(accepted: Long, dropped: Long) {
        val now = clock()
        drainCounterLines(now)
        previous = takeSnapshot(accepted, dropped, threads = readThreads() ?: previous?.threads)
        lastThreadSampleMs = now
        windowStartMs = now
    }

    /** Owner thread, once per drain batch: one clock read; samples only when a full window has passed. */
    fun sampleIfDueOnOwner(accepted: Long, dropped: Long): List<String> {
        val now = clock()
        if (windowStartMs == ROLLUP_UNSET || now - windowStartMs < ROLLUP_WINDOW_MS) return emptyList()
        return sampleOnOwner(now, accepted, dropped)
    }

    /** Owner thread, at export: samples the open window whatever its length. */
    fun flushOnOwner(accepted: Long, dropped: Long): List<String> =
        if (windowStartMs == ROLLUP_UNSET) emptyList() else sampleOnOwner(clock(), accepted, dropped)

    private fun sampleOnOwner(now: Long, accepted: Long, dropped: Long): List<String> {
        val before = previous ?: return emptyList()
        // Export may flush repeatedly; scanning every thread is limited independently of rollup flushes.
        val threads = if (now - lastThreadSampleMs >= ROLLUP_WINDOW_MS) {
            lastThreadSampleMs = now
            readThreads()
        } else null
        val after = takeSnapshot(accepted, dropped, threads = threads ?: before.threads)
        val lines = mutableListOf(sampleLine(before, after, windowMs = now - windowStartMs, now = now))
        if (threads != null && before.threads != null) lines += threadGroupLines(before.threads, threads, now)
        lines += drainCounterLines(now)
        previous = after
        windowStartMs = now
        return lines
    }

    private fun takeSnapshot(accepted: Long, dropped: Long, threads: Map<Long, ThreadTicks>?): Snapshot = Snapshot(
        uptimeMs = source.uptimeMs(),
        processCpuMs = source.processCpuMs(),
        rxBytes = source.uidRxBytes(),
        txBytes = source.uidTxBytes(),
        accepted = accepted,
        dropped = dropped,
        threads = threads,
    )

    private fun sampleLine(before: Snapshot, after: Snapshot, windowMs: Long, now: Long): String = line(
        SyncTraceEvent.ROLLUP_SAMPLE,
        now,
        listOf(
            SyncTraceField.WINDOW_MS to windowMs,
            SyncTraceField.AWAKE_MS to delta(after.uptimeMs, before.uptimeMs),
            SyncTraceField.PROCESS_CPU_MS to delta(after.processCpuMs, before.processCpuMs),
            SyncTraceField.UID_RX_BYTES to delta(after.rxBytes, before.rxBytes),
            SyncTraceField.UID_TX_BYTES to delta(after.txBytes, before.txBytes),
            SyncTraceField.RECORDS_ACCEPTED to after.accepted - before.accepted,
            SyncTraceField.DROPPED to after.dropped - before.dropped,
        ),
    )

    /** Per-slot drain (R12): a record in flight may split its count and sums across adjacent windows; totals stay exact. */
    private fun drainCounterLines(now: Long): List<String> {
        val lines = mutableListOf<String>()
        countedKinds.forEach { kind ->
            for (slot in 0..kind.overflowSlot) {
                val count = kind.count.getAndSet(slot, 0L)
                val first = kind.first.getAndSet(slot, 0L)
                val second = kind.second.getAndSet(slot, 0L)
                if (count == 0L && first == 0L && second == 0L) continue
                val fields = mutableListOf(
                    SyncTraceField.KIND to kind.code,
                    SyncTraceField.KEY to if (slot == kind.overflowSlot) OVERFLOW_KEY else slot.toLong(),
                    SyncTraceField.COUNT to count,
                )
                kind.firstField?.let { fields += it to first }
                kind.secondField?.let { fields += it to second }
                lines += line(SyncTraceEvent.ROLLUP_COUNT, now, fields)
            }
        }
        return lines
    }

    /** Per-thread deltas summed per group. A thread that exits between samples loses its last delta. */
    private fun threadGroupLines(before: Map<Long, ThreadTicks>, after: Map<Long, ThreadTicks>, now: Long): List<String> {
        val ticksPerSecond = source.clockTicksPerSecond()
        if (ticksPerSecond <= 0L) return emptyList()
        val groupTicks = LongArray(RollupThreads.GROUP_COUNT + 1)
        after.forEach { (tid, current) ->
            val previousTicks = before[tid]?.ticks
            val delta = if (previousTicks != null && current.ticks >= previousTicks) current.ticks - previousTicks else current.ticks
            groupTicks[current.group.toInt()] += delta
        }
        return (1..RollupThreads.GROUP_COUNT).filter { groupTicks[it] != 0L }.map { group ->
            val cpuMs = groupTicks[group] * MS_PER_SECOND / ticksPerSecond
            line(SyncTraceEvent.ROLLUP_COUNT, now, listOf(SyncTraceField.KIND to KIND_THREAD_GROUP, SyncTraceField.KEY to group.toLong(), SyncTraceField.CPU_MS to cpuMs))
        }
    }

    private fun readThreads(): Map<Long, ThreadTicks>? {
        val lines = source.taskStatLines() ?: return null
        val mainThread = source.mainThreadId()
        val threads = HashMap<Long, ThreadTicks>()
        lines.forEach { text ->
            val stat = RollupThreads.parse(text) ?: return@forEach
            threads[stat.tid] = ThreadTicks(RollupThreads.group(stat.tid, stat.comm, mainThread), stat.ticks)
        }
        return threads
    }

    private fun line(event: SyncTraceEvent, now: Long, fields: List<Pair<SyncTraceField, Long>>): String = buildString {
        append("event=").append(event.code)
        append(" session=").append(sessionToken)
        append(" timestamp_ms=").append(now)
        append(" trace=0")
        fields.forEach { (field, value) -> append(' ').append(field.code).append('=').append(value) }
    }

    private fun fieldValue(fields: Array<out Pair<SyncTraceField, Long>>, field: SyncTraceField, default: Long = 0L): Long =
        fields.firstOrNull { it.first == field }?.second ?: default

    /** A sentinel on either side yields the sentinel: the value is unknown, not zero. */
    private fun delta(after: Long, before: Long): Long = if (after < 0L || before < 0L) ROLLUP_UNKNOWN else after - before

    companion object {
        const val ROLLUP_WINDOW_MS = 30 * 60 * 1000L
        const val ROLLUP_UNKNOWN = -1L
        private const val ROLLUP_UNSET = Long.MIN_VALUE
        private const val SMALL_KEY_SLOTS = 64
        /** gm_link reasons are indexed by their registered number, 0 through the highest one, plus the overflow slot. */
        private val GM_LINK_SLOTS = (GoogleMessagesLinkDiagnosticReason.codes.values.maxOrNull() ?: 0L).toInt() + 2
        private const val OVERFLOW_KEY = -1L
        private const val KIND_ENQUEUE_CAUSE = 1L
        private const val KIND_HTTP_ROUTE = 2L
        private const val KIND_GM_LINK_REASON = 3L
        private const val KIND_GATEWAY_PHASE = 4L
        private const val KIND_THREAD_GROUP = 5L
        private const val MS_PER_SECOND = 1000L
    }
}
