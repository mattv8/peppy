package dev.peppy.mobile.diagnostics

import java.io.File
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DiagnosticsUploadSpoolTest {
    @get:Rule val temporaryFolder = TemporaryFolder()

    @Test fun persistsRotatesAcknowledgesAndClears() {
        val directory = temporaryFolder.newFolder()
        val spool = DiagnosticsUploadSpool(directory)
        spool.append("event=1 session=1 timestamp_ms=1 trace=1")
        assertTrue(spool.peekBatch().isEmpty())
        spool.setActive(true)
        spool.append("invalid")
        repeat(1000) { spool.append("event=1 session=1 timestamp_ms=$it trace=1 1=" + "1".repeat(600)) }
        val batch = spool.peekBatch()
        assertTrue(batch.size < 1000)
        assertTrue(directory.walkTopDown().filter { it.isFile }.sumOf { it.length() } <= DiagnosticsUploadSpool.MAX_SPOOL_BYTES)
        assertEquals(batch, DiagnosticsUploadSpool(directory).peekBatch())
        spool.acknowledgeDrained(1)
        assertEquals(batch.drop(1), spool.peekBatch().take(batch.size - 1))
        spool.clear()
        spool.append("event=1 session=1 timestamp_ms=1 trace=1")
        assertTrue(spool.peekBatch().isEmpty())
        assertTrue(directory.listFiles().isNullOrEmpty())
    }

    @Test fun acknowledgementDoesNotRemoveRecordsAppendedAfterEviction() {
        val spool = DiagnosticsUploadSpool(temporaryFolder.newFolder())
        spool.setActive(true)
        val first = "event=1 session=1 timestamp_ms=1 trace=1 1=" + "1".repeat(260_000)
        val second = "event=1 session=1 timestamp_ms=2 trace=1 1=" + "2".repeat(260_000)
        val third = "event=1 session=1 timestamp_ms=3 trace=1 1=" + "3".repeat(260_000)
        spool.append(first)
        spool.append(second)
        val batch = spool.peekBatch()
        assertEquals(listOf(first), batch)
        spool.appendBatch(listOf(third))
        spool.acknowledgeDrained(batch.size)
        assertEquals(listOf(second), spool.peekBatch())
        spool.acknowledgeDrained(1)
        assertEquals(listOf(third), spool.peekBatch())
    }

    @Test fun appendBatchWritesOneAtomicBatchAndHonorsRingCapAndInactiveState() {
        val directory = temporaryFolder.newFolder()
        val spool = DiagnosticsUploadSpool(directory)
        spool.appendBatch(listOf(record(0)))
        assertTrue(directory.listFiles().isNullOrEmpty())
        spool.setActive(true)
        val oversized = "event=1 session=1 timestamp_ms=1 trace=1 1=" + "1".repeat(DiagnosticsUploadSpool.MAX_SPOOL_BYTES)
        spool.appendBatch(listOf("invalid", oversized, record(1)))
        assertEquals(listOf(record(1)), File(directory, "records.log").readLines())
        spool.appendBatch((2 until 602).map { record(it) })
        val retained = File(directory, "records.log").readLines()
        assertEquals(512, retained.size)
        assertEquals(record(90), retained.first())
        assertEquals(record(601), retained.last())
        assertTrue(directory.walkTopDown().filter { it.isFile }.sumOf { it.length() } <= DiagnosticsUploadSpool.MAX_SPOOL_BYTES)
    }

    @Test fun fullSpoolDrainsAcrossTwoCappedBatches() {
        val spool = DiagnosticsUploadSpool(temporaryFolder.newFolder())
        spool.setActive(true)
        val records = (0 until 500).map { record(it) }
        spool.appendBatch(records)
        val first = spool.peekBatch()
        assertEquals(256, first.size)
        assertBatchWithinCaps(first)
        spool.acknowledgeDrained(first.size)
        val second = spool.peekBatch()
        assertEquals(244, second.size)
        assertBatchWithinCaps(second)
        spool.acknowledgeDrained(second.size)
        assertEquals(records, first + second)
        assertTrue(spool.peekBatch().isEmpty())
    }

    private fun assertBatchWithinCaps(batch: List<String>) {
        assertTrue(batch.size <= DiagnosticsUploadSpool.MAX_BATCH_LINES)
        assertTrue(batch.sumOf { it.toByteArray(Charsets.UTF_8).size + 1 } <= DiagnosticsUploadSpool.MAX_BATCH_BYTES)
    }

    /** A valid record of exactly 1023 bytes, so 1024 bytes with its newline. */
    private fun record(index: Int): String {
        val prefix = "event=1 session=1 timestamp_ms=$index trace=1 1="
        return prefix + "1".repeat(1023 - prefix.length)
    }
}
