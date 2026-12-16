package dev.peppy.mobile.diagnostics

import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Rollup counting, window decisions and sample lines, driven directly on the rollup the way the owner thread would. */
class SyncDiagnosticsRollupTest {
    private var now = START_MS
    private val source = FakeSource()
    private val sink = mutableListOf<String>()

    @Test fun countsEachKindByKeyWithSumsAndTheOverflowSlot() {
        rolled {
            rollup().startOnOwner(0L, 0L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 5L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 5L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 500L)
            repeat(2) {
                SyncDiagnostics.record(SyncTraceEvent.HTTP_REQUEST, SyncTraceField.ROUTE to 1L, SyncTraceField.REQUEST_BYTES to 10L, SyncTraceField.RESPONSE_BYTES to 20L)
            }
            SyncDiagnostics.record(SyncTraceEvent.GM_LINK, SyncTraceField.REASON to 381L)
            SyncDiagnostics.record(SyncTraceEvent.GM_LINK, SyncTraceField.REASON to 381L, SyncTraceField.COUNT to 4L)
            repeat(2) {
                SyncDiagnostics.record(SyncTraceEvent.GATEWAY_PHASE, SyncTraceField.PHASE to 7L, SyncTraceField.DURATION_MS to 3L, SyncTraceField.CPU_MS to 2L)
            }

            now += WINDOW_MS
            val rows = countRows(rollup().flushOnOwner(0L, 0L))

            assertEquals(2L, rows.getValue(KIND_ENQUEUE to 5L).getValue(COUNT))
            assertEquals(1L, rows.getValue(KIND_ENQUEUE to OVERFLOW_KEY).getValue(COUNT))
            val http = rows.getValue(KIND_HTTP to 1L)
            assertEquals(2L, http.getValue(COUNT))
            assertEquals(20L, http.getValue(REQUEST_BYTES))
            assertEquals(40L, http.getValue(RESPONSE_BYTES))
            assertEquals(5L, rows.getValue(KIND_GM_LINK to 381L).getValue(COUNT))
            val phase = rows.getValue(KIND_PHASE to 7L)
            assertEquals(2L, phase.getValue(COUNT))
            assertEquals(6L, phase.getValue(DURATION_MS))
            assertEquals(4L, phase.getValue(CPU_MS))
        }
    }

    @Test fun gmLinkCountersIndexEveryRegisteredReasonDirectly() {
        rolled {
            rollup().startOnOwner(0L, 0L)
            val highest = GoogleMessagesLinkDiagnosticReason.codes.values.maxOrNull()!!
            listOf(283L, 285L, 381L, highest).forEach { SyncDiagnostics.record(SyncTraceEvent.GM_LINK, SyncTraceField.REASON to it) }
            SyncDiagnostics.record(SyncTraceEvent.GM_LINK, SyncTraceField.REASON to highest + 1_000L)

            now += WINDOW_MS
            val keys = countRows(rollup().flushOnOwner(0L, 0L)).keys.filter { it.first == KIND_GM_LINK }.map { it.second }.toSet()

            assertEquals(setOf(283L, 285L, 381L, highest, OVERFLOW_KEY), keys)
        }
    }

    @Test fun countersKeepAdvancingWhenTheSinkThrows() {
        rolled(sinkFn = { error("sink failure") }) {
            rollup().startOnOwner(0L, 0L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L)

            now += WINDOW_MS
            assertEquals(2L, countRows(rollup().flushOnOwner(0L, 0L)).getValue(KIND_ENQUEUE to 3L).getValue(COUNT))
        }
    }

    @Test fun noSampleIsDueBeforeThirtyMinutesAndExactlyOneAtTheBoundary() {
        rolled {
            rollup().startOnOwner(0L, 0L)

            now += WINDOW_MS - 1
            assertTrue(rollup().sampleIfDueOnOwner(0L, 0L).isEmpty())
            now += 1L
            val lines = rollup().sampleIfDueOnOwner(0L, 0L)

            assertEquals(WINDOW_MS, rowsOf(lines, SyncTraceEvent.ROLLUP_SAMPLE).single().getValue(WINDOW))
            assertTrue(rollup().sampleIfDueOnOwner(0L, 0L).isEmpty())
        }
    }

    @Test fun flushWritesTheOpenWindowWhateverItsLength() {
        rolled {
            rollup().startOnOwner(0L, 0L)
            now += 1_000L

            assertEquals(1_000L, rowsOf(rollup().flushOnOwner(0L, 0L), SyncTraceEvent.ROLLUP_SAMPLE).single().getValue(WINDOW))
        }
    }

    @Test fun repeatedExportsDoNotRescanThreadsBeforeTheWindow() {
        rolled {
            rollup().startOnOwner(0L, 0L)
            assertEquals(1, source.threadReads)
            repeat(5) {
                now += 1_000L
                rollup().flushOnOwner(0L, 0L)
            }
            assertEquals(1, source.threadReads)
            now = START_MS + WINDOW_MS
            rollup().flushOnOwner(0L, 0L)
            assertEquals(2, source.threadReads)
        }
    }

    @Test fun flushBeforeAnyStartWritesNothing() {
        rolled {
            assertTrue(rollup().flushOnOwner(0L, 0L).isEmpty())
        }
    }

    @Test fun sampleFieldsAreDeltasFromTheInjectedSources() {
        source.uptime = 1_000L
        source.cpu = 10L
        source.rx = 100L
        source.tx = 200L
        rolled {
            rollup().startOnOwner(0L, 0L)
            now += WINDOW_MS
            source.uptime = 4_000L
            source.cpu = 25L
            source.rx = 150L
            source.tx = -1L

            val sample = rowsOf(rollup().sampleIfDueOnOwner(accepted = 7L, dropped = 2L), SyncTraceEvent.ROLLUP_SAMPLE).single()

            assertEquals(WINDOW_MS, sample.getValue(WINDOW))
            assertEquals(3_000L, sample.getValue(AWAKE))
            assertEquals(15L, sample.getValue(PROCESS_CPU))
            assertEquals(50L, sample.getValue(UID_RX))
            assertEquals(UNKNOWN, sample.getValue(UID_TX))
            assertEquals(7L, sample.getValue(RECORDS_ACCEPTED))
            assertEquals(2L, sample.getValue(DROPPED))
        }
    }

    @Test fun failedAndUnsupportedReadsYieldSentinelsAndSkipTheThreadSection() {
        source.rx = -1L
        source.cpu = 5L
        source.statLines = listOf(stat(MAIN_TID, "dev.peppy.mobile", utime = 1, stime = 1))
        rolled {
            rollup().startOnOwner(0L, 0L)
            now += WINDOW_MS
            source.cpu = -1L
            source.statLines = null

            val lines = rollup().sampleIfDueOnOwner(0L, 0L)

            val sample = rowsOf(lines, SyncTraceEvent.ROLLUP_SAMPLE).single()
            assertEquals(UNKNOWN, sample.getValue(PROCESS_CPU))
            assertEquals(UNKNOWN, sample.getValue(UID_RX))
            assertTrue(countRows(lines).keys.none { it.first == KIND_THREAD_GROUP })
        }
    }

    @Test fun threadGroupsAreDeltasSummedPerGroupFromTheTaskListing() {
        source.statLines = listOf(
            stat(MAIN_TID, "dev.peppy.mobile", utime = 10, stime = 0),
            stat(101, "pool-3-thread-1", utime = 0, stime = 0),
            stat(102, "OkHttp https", utime = 0, stime = 0),
        )
        rolled {
            rollup().startOnOwner(0L, 0L)
            now += WINDOW_MS
            source.statLines = listOf(
                stat(MAIN_TID, "dev.peppy.mobile", utime = 40, stime = 10),
                stat(101, "pool-3 (x) y", utime = 5, stime = 5),
                stat(102, "OkHttp https", utime = 0, stime = 0),
                stat(104, "DefaultDispatcher-worker-1", utime = 30, stime = 0),
            )

            val groups = countRows(rollup().sampleIfDueOnOwner(0L, 0L)).filterKeys { it.first == KIND_THREAD_GROUP }.mapKeys { it.key.second }

            assertEquals(400L, groups.getValue(RollupThreads.MAIN).getValue(CPU_MS))
            assertEquals(100L, groups.getValue(5L).getValue(CPU_MS))
            assertEquals(300L, groups.getValue(2L).getValue(CPU_MS))
            assertTrue(!groups.containsKey(4L))
        }
    }

    @Test fun parsesACommWithSpacesAndParenthesesFromTheStatLine() {
        assertEquals(RollupThreads.TaskStat(12L, "a (b) c", 15L), RollupThreads.parse("12 (a (b) c) S 1 1 1 0 0 0 0 0 0 0 7 8 0 0"))
        assertEquals(5L, RollupThreads.group(12L, "pool-1 (x)", mainThreadId = 99L))
        assertEquals(RollupThreads.MAIN, RollupThreads.group(99L, "anything", mainThreadId = 99L))
        assertEquals(RollupThreads.OTHER, RollupThreads.group(13L, "unlisted", mainThreadId = 99L))
        assertEquals(null, RollupThreads.parse("not a stat line"))
    }

    @Test fun samplesAndCountsCarryExactlyTheAllowedFieldSets() {
        val lines = fullScenarioLines()

        assertEquals(setOf(WINDOW, AWAKE, PROCESS_CPU, UID_RX, UID_TX, RECORDS_ACCEPTED, DROPPED), rowsOf(lines, SyncTraceEvent.ROLLUP_SAMPLE).single().keys)
        val counts = rowsOf(lines, SyncTraceEvent.ROLLUP_COUNT).associateBy { it.getValue(KIND) }
        assertEquals(setOf(KIND, KEY, COUNT), counts.getValue(KIND_ENQUEUE).keys)
        assertEquals(setOf(KIND, KEY, COUNT, REQUEST_BYTES, RESPONSE_BYTES), counts.getValue(KIND_HTTP).keys)
        assertEquals(setOf(KIND, KEY, COUNT), counts.getValue(KIND_GM_LINK).keys)
        assertEquals(setOf(KIND, KEY, COUNT, DURATION_MS, CPU_MS), counts.getValue(KIND_PHASE).keys)
        assertEquals(setOf(KIND, KEY, CPU_MS), counts.getValue(KIND_THREAD_GROUP).keys)
    }

    @Test fun everyLineMatchesThePatternAndStaysUnder512Bytes() {
        fullScenarioLines().forEach { line ->
            assertTrue(line, DiagnosticsLog.RECORD_PATTERN.matches(line))
            assertTrue(line, line.toByteArray().size < DiagnosticsLog.MAX_RECORD_BYTES)
        }
    }

    @Test fun recordReadsTheClockOncePerRecordAndNoMore() {
        val reads = AtomicInteger()
        SyncDiagnostics.withTestConfiguration(true, { reads.incrementAndGet(); now }, { 0L }, { }, rollup = true, rollupSource = source) {
            rollup().startOnOwner(0L, 0L)
            val before = reads.get()

            repeat(3) { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 1L) }

            assertEquals(3, reads.get() - before)
        }
    }

    @Test fun rollupStaysOffByDefaultAndWhileRecordingIsOff() {
        SyncDiagnostics.withTestConfiguration(true, { now }, { 0L }, { }) {
            assertNull(SyncDiagnostics.currentRollup())
        }
        rolled(rollup = false) {
            assertNull(SyncDiagnostics.currentRollup())
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 1L)
        }
        rolled(enabled = false, rollup = true) {
            assertNull(SyncDiagnostics.currentRollup())
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 1L)
        }

        assertEquals(0, source.reads.get())
        assertTrue(sink.none { eventOf(it) == SyncTraceEvent.ROLLUP_SAMPLE.code || eventOf(it) == SyncTraceEvent.ROLLUP_COUNT.code })
    }

    /** One line of every kind: a sample, enqueue, http, gm_link, gateway phase and a thread-group row. */
    private fun fullScenarioLines(): List<String> {
        source.statLines = listOf(stat(MAIN_TID, "dev.peppy.mobile", utime = 1, stime = 1))
        val lines = mutableListOf<String>()
        rolled {
            rollup().startOnOwner(0L, 0L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 1L)
            SyncDiagnostics.record(SyncTraceEvent.HTTP_REQUEST, SyncTraceField.ROUTE to 2L, SyncTraceField.REQUEST_BYTES to 3L, SyncTraceField.RESPONSE_BYTES to 4L)
            SyncDiagnostics.record(SyncTraceEvent.GM_LINK, SyncTraceField.REASON to 381L)
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_PHASE, SyncTraceField.PHASE to 7L, SyncTraceField.DURATION_MS to 3L, SyncTraceField.CPU_MS to 2L)
            now += WINDOW_MS
            source.statLines = listOf(stat(MAIN_TID, "dev.peppy.mobile", utime = 9, stime = 1))
            lines += rollup().sampleIfDueOnOwner(0L, 0L)
        }
        return lines
    }

    private fun rolled(
        enabled: Boolean = true,
        rollup: Boolean = true,
        sinkFn: (String) -> Unit = { sink += it },
        block: () -> Unit,
    ) {
        SyncDiagnostics.withTestConfiguration(
            enabled = enabled,
            clock = { now },
            cpuMs = { 0L },
            sink = sinkFn,
            rollup = rollup,
            rollupSource = source,
            block = block,
        )
    }

    private fun rollup(): DiagnosticsRollup = checkNotNull(SyncDiagnostics.currentRollup())

    private fun rowsOf(lines: List<String>, event: SyncTraceEvent): List<Map<Long, Long>> =
        lines.filter { eventOf(it) == event.code }.map(::fieldsOf)

    /** Count rows keyed by (kind, key); the overflow key is -1. */
    private fun countRows(lines: List<String>): Map<Pair<Long, Long>, Map<Long, Long>> =
        rowsOf(lines, SyncTraceEvent.ROLLUP_COUNT).associateBy { it.getValue(KIND) to it.getValue(KEY) }

    private fun eventOf(line: String): Long = line.substringAfter("event=").substringBefore(' ').toLong()

    private fun fieldsOf(line: String): Map<Long, Long> =
        line.split(' ').drop(RECORD_HEAD_TOKENS).associate { token -> token.substringBefore('=').toLong() to token.substringAfter('=').toLong() }

    private fun codes(vararg fields: SyncTraceField): Set<Long> = fields.map { it.code }.toSet()

    private fun stat(tid: Long, comm: String, utime: Long, stime: Long): String =
        "$tid ($comm) S 1 1 1 0 0 0 0 0 0 0 $utime $stime 0 0 20 0 1 0 0"

    private class FakeSource : RollupSystemSource {
        var uptime = 0L
        var cpu = 0L
        var rx = 0L
        var tx = 0L
        var statLines: List<String>? = emptyList()
        val reads = AtomicInteger()
        var threadReads = 0

        override fun uptimeMs(): Long = read { uptime }
        override fun processCpuMs(): Long = read { cpu }
        override fun uidRxBytes(): Long = read { rx }
        override fun uidTxBytes(): Long = read { tx }
        override fun mainThreadId(): Long = read { MAIN_TID }
        override fun clockTicksPerSecond(): Long = read { 100L }
        override fun taskStatLines(): List<String>? = read { threadReads++; statLines }

        private fun <T> read(value: () -> T): T {
            reads.incrementAndGet()
            return value()
        }
    }

    private companion object {
        const val START_MS = 1_000_000L
        const val WINDOW_MS = DiagnosticsRollup.ROLLUP_WINDOW_MS
        const val UNKNOWN = -1L
        const val OVERFLOW_KEY = -1L
        const val MAIN_TID = 100L
        const val RECORD_HEAD_TOKENS = 4
        const val KIND_ENQUEUE = 1L
        const val KIND_HTTP = 2L
        const val KIND_GM_LINK = 3L
        const val KIND_PHASE = 4L
        const val KIND_THREAD_GROUP = 5L
        val KIND = SyncTraceField.KIND.code
        val KEY = SyncTraceField.KEY.code
        val COUNT = SyncTraceField.COUNT.code
        val WINDOW = SyncTraceField.WINDOW_MS.code
        val AWAKE = SyncTraceField.AWAKE_MS.code
        val PROCESS_CPU = SyncTraceField.PROCESS_CPU_MS.code
        val UID_RX = SyncTraceField.UID_RX_BYTES.code
        val UID_TX = SyncTraceField.UID_TX_BYTES.code
        val RECORDS_ACCEPTED = SyncTraceField.RECORDS_ACCEPTED.code
        val DROPPED = SyncTraceField.DROPPED.code
        val REQUEST_BYTES = SyncTraceField.REQUEST_BYTES.code
        val RESPONSE_BYTES = SyncTraceField.RESPONSE_BYTES.code
        val DURATION_MS = SyncTraceField.DURATION_MS.code
        val CPU_MS = SyncTraceField.CPU_MS.code
    }
}
