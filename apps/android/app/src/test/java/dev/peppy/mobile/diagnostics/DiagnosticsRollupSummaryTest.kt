package dev.peppy.mobile.diagnostics

import android.content.Context
import android.net.Uri
import androidx.test.core.app.ApplicationProvider
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** Rollup behaviour through a real [DiagnosticsLog]: owner-thread windows, export, clear, disable, overflow and races. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsRollupSummaryTest {
    private val context = ApplicationProvider.getApplicationContext<Context>()
    private val retainedDirectory = File(context.noBackupFilesDir, "diagnostics")
    private val shareDirectory = File(context.cacheDir, "diagnostics-share")
    private val summaryCurrent = File(retainedDirectory, "summary-current.log")
    private val now = AtomicLong(START_MS)
    private val workerFailure = AtomicReference<Throwable?>(null)

    @After fun cleanUp() {
        retainedDirectory.deleteRecursively()
        shareDirectory.deleteRecursively()
        assertNull(workerFailure.get())
    }

    @Test fun rollupRecordsLandInTheSummaryFilesWithTheAllowedFieldSets() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L)
            now.addAndGet(WINDOW_MS)
            SyncDiagnostics.record(SyncTraceEvent.OBSERVER_HINT)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_PHASE, SyncTraceField.PHASE to 2L, SyncTraceField.DURATION_MS to 5L, SyncTraceField.CPU_MS to 1L)
            exportNow(log)
        }

        val lines = summaryCurrent.readLines()
        assertTrue("$lines", lines.all { DiagnosticsLog.RECORD_PATTERN.matches(it) })
        assertEquals(
            codes(
                SyncTraceField.VERSION_CODE,
                SyncTraceField.SOURCE_COMMIT_PREFIX,
                SyncTraceField.SOURCE_DIRTY,
                SyncTraceField.DISTRIBUTION,
                SyncTraceField.NATIVE_PROFILE,
                SyncTraceField.LINK_INCLUDED,
                SyncTraceField.WALL_CLOCK_MS,
                SyncTraceField.UPTIME_MS,
            ),
            fieldsOf(lines.first { it.startsWith("event=31 ") }).keys,
        )
        assertTrue(samplesIn(lines).isNotEmpty())
        samplesIn(lines).forEach {
            assertEquals(
                codes(SyncTraceField.WINDOW_MS, SyncTraceField.AWAKE_MS, SyncTraceField.PROCESS_CPU_MS, SyncTraceField.UID_RX_BYTES, SyncTraceField.UID_TX_BYTES, SyncTraceField.RECORDS_ACCEPTED, SyncTraceField.DROPPED),
                fieldsOf(it).keys,
            )
        }
        val expectedCountFields = mapOf(
            KIND_ENQUEUE to codes(SyncTraceField.KIND, SyncTraceField.KEY, SyncTraceField.COUNT),
            KIND_HTTP to codes(SyncTraceField.KIND, SyncTraceField.KEY, SyncTraceField.COUNT, SyncTraceField.REQUEST_BYTES, SyncTraceField.RESPONSE_BYTES),
            KIND_GM_LINK to codes(SyncTraceField.KIND, SyncTraceField.KEY, SyncTraceField.COUNT),
            KIND_PHASE to codes(SyncTraceField.KIND, SyncTraceField.KEY, SyncTraceField.COUNT, SyncTraceField.DURATION_MS, SyncTraceField.CPU_MS),
            KIND_THREAD_GROUP to codes(SyncTraceField.KIND, SyncTraceField.KEY, SyncTraceField.CPU_MS),
        )
        lines.filter { it.startsWith("event=33 ") }.forEach { line ->
            val fields = fieldsOf(line)
            assertEquals(line, expectedCountFields.getValue(fields.getValue(KIND)), fields.keys)
        }
    }

    @Test fun exportImmediatelyAfterEnablingEmitsASampleWithASmallWindow() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            exportNow(log)
        }

        val samples = samplesIn(summaryCurrent.readLines())
        assertEquals(1, samples.size)
        assertTrue(fieldsOf(samples.single()).getValue(WINDOW) <= SMALL_WINDOW_MS)
    }

    @Test fun drainCrossingTheBoundaryAndExportEachYieldOneWindowAndTheWindowsSumExactly() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            settleOwner(log)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L)
            now.set(START_MS + WINDOW_MS)
            SyncDiagnostics.record(SyncTraceEvent.OBSERVER_HINT)
            exportNow(log)
            now.addAndGet(FOLLOWING_WINDOW_MS)
            exportNow(log)
        }

        val windows = samplesIn(summaryCurrent.readLines()).map { fieldsOf(it).getValue(WINDOW) }
        assertEquals(WINDOW_MS, windows.first())
        assertEquals(FOLLOWING_WINDOW_MS, windows.last())
        assertEquals(WINDOW_MS + FOLLOWING_WINDOW_MS, windows.sum())
    }

    @Test fun queueOverflowCountsAdmittedAndDroppedRecordsSeparately() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            val release = blockOwner(log)
            repeat(QUEUE_CAPACITY + OVERFLOW_RECORDS) { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L) }
            release.countDown()
            exportNow(log)
        }

        val lines = summaryCurrent.readLines()
        val sample = fieldsOf(samplesIn(lines).single())
        assertEquals(QUEUE_CAPACITY.toLong(), sample.getValue(RECORDS_ACCEPTED))
        assertEquals(OVERFLOW_RECORDS.toLong(), sample.getValue(DROPPED))
        assertEquals(QUEUE_CAPACITY + OVERFLOW_RECORDS.toLong(), countRows(lines, KIND_ENQUEUE).getValue(REASON_KEY))
    }

    @Test fun rejectedSessionHandOffIsWrittenByTheQueuedWorkWithoutAnyRecord() {
        val log = log()
        withRecording(log) {
            val release = blockOwner(log)
            val done = CountDownLatch(1)
            repeat(OWNER_CONTROL_CAPACITY - 1) { assertTrue(log.submitOwnerTask {}) }
            assertTrue(log.submitOwnerTask { done.countDown() })
            log.setEnabled(true)
            release.countDown()
            assertTrue(done.await(5, TimeUnit.SECONDS))
            // FIFO: this task runs after every queued one, each of which ended by servicing the pending lifecycle.
            settleOwner(log)
        }

        assertEquals(1, summaryCurrent.readLines().count { it.startsWith("event=31 ") })
    }

    @Test fun countsRecordedWhileAClearIsBuildingItsSessionRecordNeverReachTheNextExport() {
        val gate = Gate()
        val log = log(gate)
        withRecording(log, recordingThread = null) {
            log.setEnabled(true)
            settleOwner(log)
            gate.arm()
            val clearing = Thread { runBlocking { log.clear() } }
            clearing.start()
            gate.awaitEntered()
            // The reset is installed and the owner is inside the new session build: these counts go to the new rollup
            // before its window starts, and the start discards them.
            val producer = Thread { repeat(PRODUCER_RECORDS) { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON) } }
            producer.start()
            producer.join()
            gate.release()
            clearing.join()
            exportNow(log)
        }

        assertTrue(countRows(summaryCurrent.readLines(), KIND_ENQUEUE).isEmpty())
    }

    @Test fun countsRecordedAfterTheNewWindowStartsButBeforeClearCompletesNeverReachTheNextExport() {
        val gate = Gate()
        val log = log(gate)
        withRecording(log, recordingThread = null) {
            log.setEnabled(true)
            settleOwner(log)
            gate.armPublish()
            val clearing = Thread { runBlocking { log.clear() } }
            clearing.start()
            // The owner has started the new window (its state publish is the next step) and the reset has not completed.
            gate.awaitPublishEntered()
            val producer = Thread { repeat(PRODUCER_RECORDS) { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON) } }
            producer.start()
            producer.join()
            gate.releasePublish()
            clearing.join()
            exportNow(log)
        }

        assertTrue(countRows(summaryCurrent.readLines(), KIND_ENQUEUE).isEmpty())
    }

    @Test fun disablingWhileTheSessionRecordIsBeingBuiltWritesNothingAfterward() {
        val gate = Gate()
        val log = log(gate)
        withRecording(log) {
            gate.arm()
            log.setEnabled(true)
            gate.awaitEntered()
            log.setEnabled(false)
            gate.release()
            settleOwner(log)
            exportNow(log)
        }

        assertFalse(summaryCurrent.isFile)
    }

    @Test fun aFailedSessionRecordAfterClearLeavesNoSampleOfTheOldBaseline() {
        val gate = Gate()
        val log = log(gate)
        withRecording(log) {
            log.setEnabled(true)
            settleOwner(log)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
            gate.failReads(FAILING_READS)
            runBlocking { log.clear() }
            now.addAndGet(POST_CLEAR_MS)
            exportNow(log)
        }

        assertFalse(summaryCurrent.isFile)
    }

    @Test fun aRecordRemovedAfterAdmissionCountsAsDroppedAndAcceptedNeverDecreases() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            settleOwner(log)
            val release = blockOwner(log)
            val done = CountDownLatch(1)
            repeat(OWNER_CONTROL_CAPACITY - 1) { assertTrue(log.submitOwnerTask {}) }
            assertTrue(log.submitOwnerTask { done.countDown() })
            // Admitted to the queue, then its drain hand-off is rejected and the record is removed.
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
            release.countDown()
            assertTrue(done.await(5, TimeUnit.SECONDS))
            settleOwner(log)
            exportNow(log)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
            exportNow(log)
        }

        val samples = samplesIn(summaryCurrent.readLines()).map(::fieldsOf)
        assertEquals(2, samples.size)
        samples.forEach {
            assertTrue("$it", it.getValue(RECORDS_ACCEPTED) >= 0L)
            assertTrue("$it", it.getValue(DROPPED) >= 0L)
        }
        assertEquals(1L, samples[0].getValue(RECORDS_ACCEPTED))
        assertEquals(1L, samples[0].getValue(DROPPED))
        assertEquals(1L, samples[1].getValue(RECORDS_ACCEPTED))
        assertEquals(0L, samples[1].getValue(DROPPED))
    }

    @Test fun clearDropsPreClearCountsAndRestartsTheWindow() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            settleOwner(log)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 4L)
            now.addAndGet(CLEAR_AT_MS)
            runBlocking { log.clear() }
            now.addAndGet(POST_CLEAR_MS)
            exportNow(log)
        }

        val lines = summaryCurrent.readLines()
        assertEquals(listOf(POST_CLEAR_MS), samplesIn(lines).map { fieldsOf(it).getValue(WINDOW) })
        assertTrue(countRows(lines, KIND_ENQUEUE).isEmpty())
    }

    @Test fun disablingAndEnablingAgainStartsWithEmptyCountersAndANewWindow() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 4L)
        }
        SyncDiagnostics.withTestConfiguration(false, { now.get() }, { 0L }, log::record) {
            log.setEnabled(false)
        }
        now.addAndGet(OFF_MS)
        withRecording(log) {
            log.setEnabled(true)
            settleOwner(log)
            now.addAndGet(POST_CLEAR_MS)
            exportNow(log)
        }

        val lines = summaryCurrent.readLines()
        assertEquals(listOf(POST_CLEAR_MS), samplesIn(lines).map { fieldsOf(it).getValue(WINDOW) })
        assertTrue(countRows(lines, KIND_ENQUEUE).isEmpty())
    }

    @Test fun clearQueuedBehindAParkedOwnerTaskLeavesOnlyTheReEmittedSessionStart() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
            runBlocking { log.export() }
            val release = blockOwner(log)
            runBlocking {
                // UNDISPATCHED: clear runs here up to its suspension in onOwner, so its task is queued behind the parked one.
                val clearing = async(start = CoroutineStart.UNDISPATCHED) { log.clear() }
                release.countDown()
                clearing.await()
            }
        }

        assertEquals(listOf("summary-current.log"), retainedDirectory.listFiles().orEmpty().map(File::getName))
        val lines = summaryCurrent.readLines()
        assertEquals(1, lines.size)
        assertTrue(lines.single().startsWith("event=31 "))
        assertTrue(shareDirectory.listFiles().orEmpty().isEmpty())
    }

    @Test fun disablingWhileAClearIsParkedWritesNothingAndLeavesNoRetainedFile() {
        val log = log()
        withRecording(log) {
            log.setEnabled(true)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
            runBlocking { log.export() }
            val release = blockOwner(log)
            runBlocking {
                val clearing = async(start = CoroutineStart.UNDISPATCHED) { log.clear() }
                log.setEnabled(false)
                release.countDown()
                clearing.await()
            }
        }

        assertTrue(retainedDirectory.listFiles().orEmpty().none(File::isFile))
    }

    @Test fun delayedSessionTaskAfterDisableWritesNothing() {
        val log = log()
        val release = blockOwner(log)
        log.setEnabled(true)
        log.setEnabled(false)
        release.countDown()

        exportNow(log)

        assertFalse(summaryCurrent.isFile)
    }

    @Test fun concurrentProducersKeepTotalsAndWindowsExactAcrossTheBoundary() {
        val log = log()
        withRecording(log, recordingThread = null) {
            log.setEnabled(true)
            settleOwner(log)
            val start = CountDownLatch(1)
            val producers = List(PRODUCERS) { producer ->
                Thread {
                    assertTrue(start.await(5, TimeUnit.SECONDS))
                    repeat(RECORDS_PER_PRODUCER) { index ->
                        SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to PRODUCER_REASON)
                        if (producer == 0 && index == HALFWAY) now.addAndGet(WINDOW_MS)
                    }
                }
            }
            producers.forEach(Thread::start)
            start.countDown()
            producers.forEach(Thread::join)
            exportNow(log)
        }

        val lines = summaryCurrent.readLines()
        assertEquals(now.get() - START_MS, samplesIn(lines).sumOf { fieldsOf(it).getValue(WINDOW) })
        assertEquals((PRODUCERS * RECORDS_PER_PRODUCER).toLong(), countRows(lines, KIND_ENQUEUE).getValue(PRODUCER_REASON))
    }

    private fun withRecording(
        log: DiagnosticsLog,
        recordingThread: Thread? = Thread.currentThread(),
        block: () -> Unit,
    ) {
        SyncDiagnostics.withTestConfiguration(
            enabled = true,
            clock = { now.get() },
            cpuMs = { 0L },
            sink = log::record,
            recordingThread = recordingThread,
            rollup = true,
            rollupSource = FixedSource,
            block = block,
        )
    }

    private fun exportNow(log: DiagnosticsLog) {
        runBlocking { log.export() }
    }

    /** Waits until the owner has run everything queued so far, so a start queued before a clock change keeps its time. */
    private fun settleOwner(log: DiagnosticsLog) {
        val done = CountDownLatch(1)
        assertTrue(log.submitOwnerTask { done.countDown() })
        assertTrue(done.await(5, TimeUnit.SECONDS))
    }

    /** Parks the owner thread until the returned latch is released, so queued work can be arranged deterministically. */
    private fun blockOwner(log: DiagnosticsLog): CountDownLatch {
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        assertTrue(log.submitOwnerTask {
            started.countDown()
            if (!release.await(5, TimeUnit.SECONDS)) workerFailure.compareAndSet(null, AssertionError("owner release timed out"))
        })
        assertTrue(started.await(5, TimeUnit.SECONDS))
        return release
    }

    private fun log(gate: Gate = Gate()): DiagnosticsLog =
        DiagnosticsLog(
            context,
            { file -> Uri.fromFile(file) },
            { emptyList() },
            SessionStartRecord(session = { 7L }, elapsedMs = { 1L }, wallClockMs = { 2L }, uptimeMs = { gate.read() }),
            null,
            { _, _, _ -> gate.onPublish() },
        )

    /**
     * Parks the owner at known points. [arm] blocks the next session-value read and [awaitEntered] returns once it is
     * blocked; [failReads] makes the next reads throw. [armPublish] blocks the next owner-side state publish the same way.
     */
    private inner class Gate {
        private val armed = AtomicBoolean(false)
        private val failingReads = AtomicInteger(0)
        private val entered = CountDownLatch(1)
        private val released = CountDownLatch(1)
        private val publishArmed = AtomicBoolean(false)
        private val publishEntered = CountDownLatch(1)
        private val publishReleased = CountDownLatch(1)

        fun arm() = armed.set(true)
        fun failReads(count: Int) = failingReads.set(count)
        fun awaitEntered() = assertTrue(entered.await(5, TimeUnit.SECONDS))
        fun release() = released.countDown()
        fun armPublish() = publishArmed.set(true)
        fun awaitPublishEntered() = assertTrue(publishEntered.await(5, TimeUnit.SECONDS))
        fun releasePublish() = publishReleased.countDown()

        fun read(): Long {
            if (failingReads.getAndUpdate { if (it > 0) it - 1 else 0 } > 0) error("session value unavailable")
            if (armed.compareAndSet(true, false)) {
                entered.countDown()
                if (!released.await(5, TimeUnit.SECONDS)) workerFailure.compareAndSet(null, AssertionError("gate release timed out"))
            }
            return SESSION_VALUE
        }

        fun onPublish() {
            if (publishArmed.compareAndSet(true, false)) {
                publishEntered.countDown()
                if (!publishReleased.await(5, TimeUnit.SECONDS)) workerFailure.compareAndSet(null, AssertionError("publish release timed out"))
            }
        }
    }

    private fun samplesIn(lines: List<String>): List<String> = lines.filter { it.startsWith("event=32 ") }

    /** Summed COUNT per key across every window in [lines], so one key split over several samples still totals. */
    private fun countRows(lines: List<String>, kind: Long): Map<Long, Long> =
        lines.filter { it.startsWith("event=33 ") }.map(::fieldsOf).filter { it.getValue(KIND) == kind }
            .groupingBy { it.getValue(KEY) }
            .fold(0L) { sum, row -> sum + row.getValue(COUNT) }

    private fun fieldsOf(line: String): Map<Long, Long> =
        line.split(' ').drop(RECORD_HEAD_TOKENS).associate { token -> token.substringBefore('=').toLong() to token.substringAfter('=').toLong() }

    private fun codes(vararg fields: SyncTraceField): Set<Long> = fields.map { it.code }.toSet()

    private object FixedSource : RollupSystemSource {
        override fun uptimeMs(): Long = 1_000L
        override fun processCpuMs(): Long = 5L
        override fun uidRxBytes(): Long = -1L
        override fun uidTxBytes(): Long = -1L
        override fun mainThreadId(): Long = 1L
        override fun clockTicksPerSecond(): Long = 100L
        override fun taskStatLines(): List<String>? = null
    }

    private companion object {
        const val START_MS = 1_000_000L
        const val WINDOW_MS = DiagnosticsRollup.ROLLUP_WINDOW_MS
        const val SMALL_WINDOW_MS = 1_000L
        const val FOLLOWING_WINDOW_MS = 10_000L
        const val POST_CLEAR_MS = 500L
        const val CLEAR_AT_MS = 1_000L
        const val OFF_MS = 500L
        /** The log's record queue size; the overflow test fills it while the owner is parked. */
        const val QUEUE_CAPACITY = 256
        const val OVERFLOW_RECORDS = 44
        const val OWNER_CONTROL_CAPACITY = 8
        const val PRODUCERS = 8
        const val RECORDS_PER_PRODUCER = 200
        const val HALFWAY = 100
        const val RECORD_HEAD_TOKENS = 4
        val KIND = SyncTraceField.KIND.code
        val KEY = SyncTraceField.KEY.code
        val COUNT = SyncTraceField.COUNT.code
        val WINDOW = SyncTraceField.WINDOW_MS.code
        val RECORDS_ACCEPTED = SyncTraceField.RECORDS_ACCEPTED.code
        val DROPPED = SyncTraceField.DROPPED.code
        /** Reason code used by the enqueue-count records in this file. */
        const val REASON_KEY = 3L
        const val PRODUCER_REASON = 1L
        const val PRODUCER_RECORDS = 50
        const val SESSION_VALUE = 3L
        /** Enough failing session builds to outlast the retries of one clear and one export. */
        const val FAILING_READS = 50
        const val KIND_ENQUEUE = 1L
        const val KIND_HTTP = 2L
        const val KIND_GM_LINK = 3L
        const val KIND_PHASE = 4L
        const val KIND_THREAD_GROUP = 5L
    }
}
