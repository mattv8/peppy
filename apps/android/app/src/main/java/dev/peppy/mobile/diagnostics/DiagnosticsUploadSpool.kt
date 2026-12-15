package dev.peppy.mobile.diagnostics

import android.content.Context
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption

internal class DiagnosticsUploadSpool(private val directory: File) {
    constructor(context: Context) : this(File(context.noBackupFilesDir, "diagnostics-spool"))

    private val file = File(directory, "records.log")
    private var active = false
    private var outstanding: List<String>? = null
    private var evictedFromOutstanding = 0

    @Synchronized fun setActive(active: Boolean) { this.active = active }

    @Synchronized fun append(line: String) = appendBatch(listOf(line))

    @Synchronized fun appendBatch(lines: List<String>) {
        if (!active) return
        val valid = lines.filter { DiagnosticsLog.RECORD_PATTERN.matches(it) && recordBytes(it) <= MAX_SPOOL_BYTES }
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
