package dev.peppy.mobile.diagnostics

import android.app.Application
import android.net.Uri
import androidx.test.core.app.ApplicationProvider
import java.io.File
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TestRule
import org.junit.runner.RunWith
import org.junit.runners.model.Statement
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
// Keep PeppyApplication's startup recorder and rollup out of the fixture's log files.
@Config(sdk = [34], application = Application::class)
class DiagnosticsSummaryRetentionTest {
    private val context = ApplicationProvider.getApplicationContext<android.content.Context>()
    private val retainedDirectory = File(context.noBackupFilesDir, "diagnostics")
    private val shareDirectory = File(context.cacheDir, "diagnostics-share")
    private val summaryCurrent = File(retainedDirectory, "summary-current.log")
    private val summaryPrevious = File(retainedDirectory, "summary-previous.log")
    private val detailCurrent = File(retainedDirectory, "current.log")
    private val detailPrevious = File(retainedDirectory, "previous.log")
    private var exportedFile = File(shareDirectory, "unexported")

    // Supply summary records explicitly; exports must not flush a rollup inherited from another test.
    @get:Rule
    val isolateSyncDiagnostics = TestRule { base, _ ->
        object : Statement() {
            override fun evaluate() {
                SyncDiagnostics.withTestConfiguration(
                    enabled = false,
                    clock = { 0L },
                    cpuMs = { 0L },
                    sink = {},
                    block = base::evaluate,
                )
            }
        }
    }

    @After fun cleanUp() {
        retainedDirectory.deleteRecursively()
        shareDirectory.deleteRecursively()
    }

    @Test fun enablingRecordingWritesOneSessionStartToTheSummaryFileOnly() = runBlocking {
        val log = log()

        log.setEnabled(true)
        log.export()

        assertEquals(listOf(sessionLine()), summaryCurrent.readLines())
        assertFalse(detailCurrent.exists())
    }

    @Test fun enablingRecordingMidProcessWritesAgainAndNothingIsWrittenWhileOff() = runBlocking {
        val log = log()
        log.setEnabled(true)
        log.export()
        log.setEnabled(false)
        log.record(record(1, " 30=1"))

        log.setEnabled(true)
        log.export()

        assertEquals(2, summaryCurrent.readLines().count { it.startsWith("event=31 ") })
        assertFalse(detailCurrent.exists())
    }

    @Test fun clearWhileRecordingLeavesOnlyTheReEmittedSessionStart() = runBlocking {
        val log = log()
        log.setEnabled(true)
        submitSummary(log, record(33, " 19=5"))
        log.export()

        log.clear()

        assertEquals(listOf(sessionLine()), summaryCurrent.readLines())
        assertFalse(summaryPrevious.exists())
        assertFalse(detailCurrent.exists())
    }

    @Test fun clearWhileOffRemovesSummaryFilesAndWritesNothing() = runBlocking {
        val log = log()
        log.setEnabled(true)
        submitSummary(log, record(33, " 19=5"))
        log.export()
        log.setEnabled(false)

        log.clear()

        assertTrue(retainedDirectory.listFiles().orEmpty().isEmpty())
    }

    @Test fun recordingOffCreatesNoRetainedFilesForSummaryWrites() = runBlocking {
        val log = log()

        log.record(record(31))
        submitSummary(log, record(33, " 19=5"))
        log.export()

        assertFalse(retainedDirectory.exists())
    }

    @Test fun summaryEventsAreRoutedToTheSummaryFilesAndOtherEventsToDetail() = runBlocking {
        val log = log()
        log.setEnabled(true)
        listOf(1, 34, 31, 32, 33, 2).forEach { event -> log.record(record(event, " 30=$event")) }

        log.export()

        assertEquals(listOf("1", "34", "2"), detailCurrent.readLines().map(::eventCode))
        assertEquals(listOf("31", "31", "32", "33"), summaryCurrent.readLines().map(::eventCode))
    }

    @Test fun summaryRotationReopensTheFileWithItsSessionStart() = runBlocking {
        val log = log()
        log.setEnabled(true)
        repeat(1_000) { index ->
            log.record(record(33, " 19=$index 31=${digits(400)}"))
            if (index % SUMMARY_BATCH == SUMMARY_BATCH - 1) log.export()
        }

        log.export()

        assertTrue(summaryPrevious.isFile)
        assertTrue(summaryPrevious.readLines().first().startsWith("event=31 session=7 "))
        assertTrue(summaryCurrent.readLines().first().startsWith("event=31 session=7 "))
        assertEquals(1, summaryCurrent.readLines().count { it.startsWith("event=31 ") })
    }

    @Test fun detailFloodRotatesDetailFilesAndLeavesSummaryRecordsIntact() = runBlocking {
        val log = log()
        log.setEnabled(true)
        submitSummary(log, record(33, " 19=77"))
        log.export()

        flood(log)

        assertTrue(detailPrevious.isFile)
        assertTrue(summaryCurrent.readLines().any { it.endsWith(" 19=77") })
        assertFalse(detailCurrent.readLines().any { it.contains(" 30=0 ") })
        assertTrue(detailCurrent.readLines().any { it.contains(" 30=9999 ") })
        assertTrue(detailCurrent.length() <= DETAIL_CAP)
        assertTrue(detailPrevious.length() <= DETAIL_CAP)
        assertTrue(retainedBytes() <= MAX_TOTAL_BYTES)
    }

    @Test fun exportWritesSummaryOldestFirstThenDetailRecords() = runBlocking {
        val log = log()
        log.setEnabled(true)
        log.record(record(1, " 30=1"))
        log.record(record(33, " 19=1"))
        log.record(record(32, " 19=2"))
        log.record(record(1, " 30=2"))

        log.export()

        val lines = exportedFile.readLines()
        assertEquals(7, lines.size)
        assertEquals(sessionLine(), lines[2])
        assertEquals(record(33, " 19=1"), lines[3])
        assertEquals(record(32, " 19=2"), lines[4])
        assertEquals(record(1, " 30=1"), lines[5])
        assertEquals(record(1, " 30=2"), lines[6])
    }

    @Test fun exportKeepsSummaryRecordsWithinTheFourMiBCapAfterDetailFlood() = runBlocking {
        val log = log()
        log.setEnabled(true)
        submitSummary(log, record(33, " 19=77"))

        flood(log)
        log.export()

        assertTrue(exportedFile.readLines().any { it.endsWith(" 19=77") })
        assertTrue(exportedFile.length() <= MAX_TOTAL_BYTES)
    }

    @Test fun selectExportRecordsReservesSummaryBeforeNewestDetail() {
        val summary = List(2) { ByteArray(99) }
        val detail = List(10) { ByteArray(99) }

        val selected = DiagnosticsLog.selectExportRecords(summary, detail, budget = 450L)

        assertEquals(4, selected.size)
        assertSame(summary[0], selected[0])
        assertSame(summary[1], selected[1])
        assertSame(detail[8], selected[2])
        assertSame(detail[9], selected[3])
    }

    @Test fun selectExportRecordsKeepsNewestSummaryWhenSummaryAloneExceedsBudget() {
        val summary = List(5) { ByteArray(99) }
        val detail = List(3) { ByteArray(99) }

        val selected = DiagnosticsLog.selectExportRecords(summary, detail, budget = 250L)

        assertEquals(2, selected.size)
        assertSame(summary[3], selected[0])
        assertSame(summary[4], selected[1])
    }

    @Test fun publishedRetainedSizeIncludesSummaryFiles() = runBlocking {
        val published = AtomicLong(-1)
        val log = log(onState = { bytes, _, _ -> published.set(bytes) })
        log.setEnabled(true)
        submitSummary(log, record(33, " 19=9"))

        log.export()

        assertTrue(summaryCurrent.isFile)
        assertEquals(retainedBytes(), published.get())
    }

    private suspend fun flood(log: DiagnosticsLog) {
        repeat(10_000) { index ->
            log.record(record(1, " 30=$index 31=${digits(400)}"))
            if (index % 200 == 199) log.export()
        }
        log.export()
    }

    private fun log(onState: (Long, Long, DiagnosticsError?) -> Unit = { _, _, _ -> }): DiagnosticsLog =
        DiagnosticsLog(
            context,
            { file ->
                exportedFile = file
                Uri.fromFile(file)
            },
            { emptyList() },
            SessionStartRecord(session = { 7L }, elapsedMs = { 1L }, wallClockMs = { 2L }, uptimeMs = { 3L }),
            null,
            onState,
        )

    private fun sessionLine(): String = SessionStartRecord(session = { 7L }, elapsedMs = { 1L }, wallClockMs = { 2L }, uptimeMs = { 3L }).line()

    /** Summary rows travel the real path: queued by record, routed to the summary class by the drain that export runs. */
    private suspend fun submitSummary(log: DiagnosticsLog, line: String) {
        log.record(line)
        log.export()
    }

    private fun retainedBytes(): Long = retainedDirectory.listFiles().orEmpty().filter(File::isFile).sumOf(File::length)

    private fun eventCode(line: String): String = line.substringAfter("event=").substringBefore(' ')

    private fun record(event: Int = 1, fields: String = ""): String = "event=$event session=1 timestamp_ms=1 trace=1$fields"

    private fun digits(count: Int): String = "9".repeat(count)

    private companion object {
        const val MAX_TOTAL_BYTES = 4L * 1024 * 1024
        const val DETAIL_CAP = 1792L * 1024
        /** Records per export in the summary flood: below the 256-record queue, so none is dropped. */
        const val SUMMARY_BATCH = 100
    }
}
