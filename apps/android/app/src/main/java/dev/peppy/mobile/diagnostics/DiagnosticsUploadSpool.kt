package dev.peppy.mobile.diagnostics

import android.content.Context
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption

/** One record for the upload spool, with the spool epoch that was current when the record was admitted. */
internal class SpoolEntry(val line: String, val epoch: Long)

internal class DiagnosticsUploadSpool(private val directory: File) {
    constructor(context: Context) : this(File(context.noBackupFilesDir, "diagnostics-spool"))

    private val file = File(directory, "records.log")
    private var active = false
    /**
     * Rotates on every [setActive] call and on [clear]. An entry is spooled only while its admission epoch is still
     * current, so records admitted before a grant, or under an earlier grant, never upload after a stop, regrant or clear.
     */
    @Volatile private var rotatingEpoch = 0L
    private var outstanding: List<String>? = null
    private var evictedFromOutstanding = 0

    @Synchronized fun setActive(active: Boolean) {
        this.active = active
        rotatingEpoch++
    }

    /** The epoch a record admitted now belongs to. */
    fun epoch(): Long = rotatingEpoch

    @Synchronized fun append(line: String) = appendBatch(listOf(line))

    /** Spools [lines] under the epoch current at this call. */
    @Synchronized fun appendBatch(lines: List<String>) = appendEntries(lines.map { SpoolEntry(it, rotatingEpoch) })

    /** Spools the entries whose epoch is still current, as one atomic write. Stale or inactive entries are dropped. */
    @Synchronized fun appendEntries(entries: List<SpoolEntry>) {
        if (!active) return
        val valid = entries
            .filter { it.epoch == rotatingEpoch && DiagnosticsLog.RECORD_PATTERN.matches(it.line) && recordBytes(it.line) <= MAX_SPOOL_BYTES }
            .map { it.line }
        if (valid.isEmpty()) return
        val records = read().toMutableList()
        var total = records.sumOf { recordBytes(it) }
        var evicted = 0
        for (line in valid) {
            val size = recordBytes(line)
            while (total + size > MAX_SPOOL_BYTES) {
                total -= recordBytes(records[evicted])
                evicted++
            }
            records.add(line)
            total += size
        }
        records.subList(0, evicted).clear()
        write(records)
        outstanding?.let { evictedFromOutstanding = (evictedFromOutstanding + evicted).coerceAtMost(it.size) }
    }

    @Synchronized fun peekBatch(): List<String> {
        val batch = ArrayList<String>()
        var bytes = 0
        for (line in read()) {
            if (batch.size >= MAX_BATCH_LINES) break
            val size = recordBytes(line)
            if (batch.isNotEmpty() && bytes + size > MAX_BATCH_BYTES) break
            batch.add(line)
            bytes += size
        }
        outstanding = batch
        evictedFromOutstanding = 0
        return batch
    }

    @Synchronized fun acknowledgeDrained(count: Int) {
        require(count >= 0)
        val snapshot = outstanding ?: return
        val remove = (count.coerceAtMost(snapshot.size) - evictedFromOutstanding).coerceAtLeast(0)
        if (remove > 0) write(read().drop(remove))
        outstanding = null
        evictedFromOutstanding = 0
    }

    @Synchronized fun clear() {
        active = false
        rotatingEpoch++
        outstanding = null
        evictedFromOutstanding = 0
        if (directory.exists() && !directory.deleteRecursively()) error("Unable to clear diagnostic spool")
    }

    private fun read(): List<String> = if (file.exists()) file.readLines() else emptyList()

    private fun write(records: List<String>) {
        if (!directory.isDirectory && !directory.mkdirs()) error("Unable to create diagnostic spool")
        val temporary = File(directory, "records.tmp")
        try {
            temporary.outputStream().bufferedWriter(Charsets.UTF_8).use { writer ->
                records.forEach { writer.write(it); writer.newLine() }
            }
            Files.move(temporary.toPath(), file.toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE)
        } finally {
            temporary.delete()
        }
    }

    private fun recordBytes(line: String): Int = line.toByteArray(Charsets.UTF_8).size + 1

    companion object {
        const val MAX_SPOOL_BYTES = 512 * 1024
        const val MAX_BATCH_BYTES = 256 * 1024
        const val MAX_BATCH_LINES = 2_000
    }
}
