package dev.peppy.mobile.diagnostics

import android.content.Context
import android.net.Uri
import androidx.annotation.VisibleForTesting
import androidx.core.content.FileProvider
import dev.peppy.mobile.BuildConfig
import dev.peppy.mobile.R
import dev.peppy.mobile.googlemessages.GoogleMessagesLink
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.util.ArrayDeque
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import uniffi.peppy_mobile_bindings.NativeLiveTypingCauseName
import uniffi.peppy_mobile_bindings.liveTypingCauseNames

internal class DiagnosticsLog(
    private val context: Context,
    private val uriFactory: (File) -> Uri = { file ->
        FileProvider.getUriForFile(context, "${BuildConfig.APPLICATION_ID}.mms-files", file)
    },
    private val causeNames: () -> List<NativeLiveTypingCauseName> = ::liveTypingCauseNames,
    private val sessionStart: SessionStartRecord = SessionStartRecord(linkIncluded = { GoogleMessagesLink.available(context) }),
    /** Bounded upload spool fed, on the owner thread, with every record written while auto-share is active. */
    private val spool: DiagnosticsUploadSpool? = null,
    private val onState: (Long, Long, DiagnosticsError?) -> Unit,
) {
    private data class Record(val generation: Long, val sequence: Long, val text: String, val spoolEpoch: Long)

    /** One recording generation: the rollup its counts belong to, and whether its session record and window start are written. */
    private class Lifecycle(val rollup: DiagnosticsRollup?) {
        var started = false
    }

    private val records = ArrayBlockingQueue<Record>(QUEUE_CAPACITY)
    private val dropped = AtomicLong()
    /** Issues the drain barrier: every record that takes a sequence before an export is drained by it. */
    private val sequences = AtomicLong()
    /** Records that entered the queue; RECORDS_ACCEPTED counts the window's delta of this. */
    private val admitted = AtomicLong()
    private val enabled = AtomicBoolean(false)
    private val clearing = AtomicBoolean(false)
    private val generation = AtomicLong()
    /** Orders the generation flip, the lifecycle swap and every owner write that depends on them. Never held by record(). */
    private val lifecycleLock = Any()
    /** Guarded by [lifecycleLock]: the current generation's lifecycle, or null while recording is off. */
    private var lifecycle: Lifecycle? = null
    private val drainScheduled = AtomicBoolean(false)
    private val startupScheduled = AtomicBoolean(false)
    private val owner = ThreadPoolExecutor(
        1, 1, IDLE_TIMEOUT_SECONDS, TimeUnit.SECONDS,
        ArrayBlockingQueue(CONTROL_QUEUE_CAPACITY),
        { runnable -> Thread(runnable, "peppy-diagnostics-writer").apply { isDaemon = true } },
        ThreadPoolExecutor.AbortPolicy(),
    ).apply { allowCoreThreadTimeOut(true) }
    private val directory = File(context.noBackupFilesDir, "diagnostics")
    private val shareDirectory = File(context.cacheDir, "diagnostics-share")

    // Owner-thread state. File.length() is never used while a buffered stream is open.
    private val detail = Retention(CURRENT_FILE, PREVIOUS_FILE, DETAIL_FILE_BYTES)
    private val summary = Retention(SUMMARY_CURRENT_FILE, SUMMARY_PREVIOUS_FILE, SUMMARY_FILE_BYTES)
    private val retentions = listOf(detail, summary)
    private val retainedBytes: Long get() = retentions.sumOf { it.bytes }
    private var repaired = false
    /** Owner thread: the session anchors seen so far, by session token, from session_start lines with a wall clock. */
    private val anchors = HashMap<String, SessionAnchor>()
    /** False until the retained files are scanned, and after a failure that leaves their sizes or spans unmeasured. */
    private var spansKnown = false
    /** Cached for [retainedTimeRangeMs]: written on the owner thread, read from any thread. */
    @Volatile private var retainedRange: Pair<Long, Long>? = null

    /** One retained class: a current and a previous file, each rotated at [maxFileBytes]. */
    private inner class Retention(private val currentName: String, private val previousName: String, val maxFileBytes: Long) {
        var currentSize = 0L
        var previousSize = 0L
        var currentSpan = TimeSpan()
        var previousSpan = TimeSpan()
        val bytes: Long get() = currentSize + previousSize
        val current: File get() = File(directory, currentName)
        val previous: File get() = File(directory, previousName)

        fun files(): List<File> = listOf(previous, current).filter(File::isFile)

        fun measure() {
            previousSize = previous.takeIf(File::isFile)?.length() ?: 0
            currentSize = current.takeIf(File::isFile)?.length() ?: 0
        }

        fun reset() {
            currentSize = 0
            previousSize = 0
        }

        fun repair() {
            previousSize = repairFile(previous, maxFileBytes)
            currentSize = repairFile(current, maxFileBytes)
        }
    }

    fun initialize() {
        if (startupScheduled.compareAndSet(false, true)) {
            submitOwner {
                try {
                    repairRetainedFiles()
                    publish(null)
                } catch (_: Exception) {
                    handleStorageFailure()
                }
            }
        }
    }

    fun setEnabled(value: Boolean) {
        val nextGeneration = synchronized(lifecycleLock) {
            val next = generation.incrementAndGet()
            enabled.set(value)
            lifecycle = if (value) Lifecycle(SyncDiagnostics.currentRollup()) else null
            next
        }
        if (!value) {
            records.removeIf { it.generation < nextGeneration }
        } else {
            // A rejected hand-off is serviced by the end-of-task check in submitOwner.
            submitOwner { beginRecordingOnOwner() }
            if (records.isNotEmpty()) scheduleDrain()
        }
    }

    /**
     * The wall-clock span of the retained records, from cached anchored times. Null when it is unknown: no retained
     * records, or any retained record whose session has no trusted anchor in the retained files or this process.
     */
    fun retainedTimeRangeMs(): Pair<Long, Long>? = retainedRange

    fun record(line: String) {
        val recordGeneration = generation.get()
        if (!enabled.get() || clearing.get()) return
        val bytes = line.toByteArray(StandardCharsets.UTF_8)
        if (!RECORD_PATTERN.matches(line) || bytes.size + NEWLINE_BYTES > MAX_RECORD_BYTES) {
            dropped.incrementAndGet()
            return
        }
        val record = Record(recordGeneration, sequences.incrementAndGet(), line, spoolEpochNow())
        if (!enabled.get() || generation.get() != recordGeneration || clearing.get() || !records.offer(record)) {
            dropped.incrementAndGet()
            return
        }
        admitted.incrementAndGet()
        scheduleDrain(record)
    }

    suspend fun export(): Uri? = onOwner {
        try {
            beginRecordingOnOwner()
            repairRetainedFiles()
            drainThrough(generation.get(), sequences.get())
            sampleRollupOnOwner(forced = true)
            createSnapshot()
        } catch (_: Exception) {
            publish(DiagnosticsError.EXPORT)
            null
        }
    }

    /**
     * The newest retained records for a one-click report: the state record first, then summary and detail records.
     * State, session anchors and retained records share the report line and byte budgets. Non-anchor records are
     * ranked by wall-clock estimate, so a rebooted session's records outrank an older session's high elapsed time.
     */
    suspend fun readRetainedReportLines(): List<String> = onOwner {
        repairRetainedFiles()
        if (retainedBytes == 0L) return@onOwner emptyList()
        sampleRollupOnOwner(forced = false)
        val summaryLines = readRecords(summary).map { String(it, StandardCharsets.UTF_8) }
        val detailLines = readRecords(detail).takeLast(MAX_REPORT_DETAIL_RECORDS).map { String(it, StandardCharsets.UTF_8) }
        if (summaryLines.isEmpty() && detailLines.isEmpty()) {
            emptyList()
        } else {
            val state = stateRecord()
            var bytes = state.toByteArray(StandardCharsets.UTF_8).size + NEWLINE_BYTES
            val candidates = summaryLines + detailLines
            val anchors = sessionAnchors(candidates)
            val wallClocks = wallClockEstimates(summaryLines, anchors) + wallClockEstimates(detailLines, anchors)
            val selected = BooleanArray(candidates.size)
            var count = 1
            fun select(index: Int) {
                val size = candidates[index].toByteArray(StandardCharsets.UTF_8).size + NEWLINE_BYTES
                if (count < MAX_REPORT_LINES && bytes + size <= REPORT_BYTES) {
                    selected[index] = true
                    count++
                    bytes += size
                }
            }
            candidates.indices.reversed().filter { isSessionStart(candidates[it]) }.forEach(::select)
            candidates.indices
                .filterNot { isSessionStart(candidates[it]) }
                .sortedWith(compareByDescending<Int> { wallClocks[it] }.thenByDescending { it })
                .forEach(::select)
            listOf(state) + candidates.filterIndexed { index, _ -> selected[index] }
        }
    }

    suspend fun clear(): Boolean {
        clearing.set(true)
        // No lifecycle while the reset is in flight: owner tasks still queued from before must not start recording
        // into files that are about to be deleted. The fresh lifecycle is published on the owner, after the deletes.
        val reset = synchronized(lifecycleLock) {
            val next = ClearReset(generation.incrementAndGet(), if (enabled.get()) Lifecycle(SyncDiagnostics.newRollup()) else null)
            lifecycle = null
            next
        }
        records.clear()
        return try {
            onOwner {
                var failed = false
                failed = deleteContents(directory) || failed
                failed = deleteContents(shareDirectory) || failed
                failed = runCatching { spool?.clear() }.isFailure || failed
                refreshRetainedSizes()
                repaired = !failed
                if (!failed) {
                    anchors.clear()
                    retentions.forEach { it.currentSpan = TimeSpan(); it.previousSpan = TimeSpan() }
                    spansKnown = true
                }
                publishReset(reset)
                beginRecordingOnOwner()
                publish(if (failed) DiagnosticsError.CLEAR else null)
                !failed
            }
        } finally {
            clearing.set(false)
            synchronized(lifecycleLock) {
                // A hand-off that was rejected or whose body failed never published the reset; publish it here, unless a
                // newer generation has replaced it. Then install the fresh counter object, but only while it is current.
                if (lifecycle == null && generation.get() == reset.generation) lifecycle = reset.fresh
                if (lifecycle === reset.fresh) reset.fresh?.rollup?.let(SyncDiagnostics::installRollup)
            }
        }
    }

    /** The generation a clear created, and the lifecycle it will publish once its files are deleted. */
    private class ClearReset(val generation: Long, val fresh: Lifecycle?)

    /** Owner thread, inside clear: publishes the reset's lifecycle only while its generation is still current. */
    private fun publishReset(reset: ClearReset) {
        synchronized(lifecycleLock) {
            if (generation.get() == reset.generation && enabled.get()) lifecycle = reset.fresh
        }
    }

    private fun scheduleDrain(record: Record? = null) {
        if (!drainScheduled.compareAndSet(false, true)) return
        if (!submitOwner {
                try {
                    beginRecordingOnOwner()
                    repairRetainedFiles()
                    drainThrough(generation.get(), Long.MAX_VALUE, BATCH_SIZE)
                    sampleRollupOnOwner(forced = false)
                } catch (_: Exception) {
                    handleStorageFailure()
                } finally {
                    drainScheduled.set(false)
                    if (records.isNotEmpty() && enabled.get() && !clearing.get()) scheduleDrain()
                }
            }) {
            drainScheduled.set(false)
            // Admitted stays admitted (RECORDS_ACCEPTED never decreases); the removal is a drop.
            if (record != null && records.remove(record)) dropped.incrementAndGet()
        }
    }

    private fun drainThrough(activeGeneration: Long, barrier: Long, limit: Int = QUEUE_CAPACITY) {
        val batch = ArrayList<SpoolEntry>(BATCH_SIZE)
        var drained = 0
        while (drained < limit) {
            if ((records.peek() ?: break).sequence > barrier) break
            val record = records.poll() ?: continue
            drained += 1
            if (record.sequence <= barrier && record.generation == activeGeneration && generation.get() == activeGeneration && enabled.get() && !clearing.get()) {
                batch += SpoolEntry(record.text, record.spoolEpoch)
                if (batch.size == BATCH_SIZE) {
                    appendBatch(batch)
                    batch.clear()
                }
            }
        }
        if (batch.isNotEmpty()) appendBatch(batch)
        if (drained > 0) publish(null)
    }

    private fun appendBatch(batch: List<SpoolEntry>) {
        val (summaryLines, detailLines) = batch.partition { isSummaryRecord(it.line) }
        appendLines(detail, detailLines)
        appendLines(summary, summaryLines)
    }

    private fun appendLines(retention: Retention, lines: List<SpoolEntry>) {
        if (lines.isEmpty()) return
        if (!directory.exists() && !directory.mkdirs()) throw IllegalStateException("diagnostics directory unavailable")
        val appender = Appender(retention)
        try {
            lines.forEach(appender::add)
        } finally {
            appender.close()
        }
    }

    /** Owns the open stream for one retained class during a single append; a summary file always opens with a session record. */
    private inner class Appender(private val retention: Retention) {
        private var output: BufferedOutputStream? = null
        private val spooled = ArrayList<SpoolEntry>()

        fun add(entry: SpoolEntry) {
            val bytes = entry.line.toByteArray(StandardCharsets.UTF_8)
            if (retention.currentSize + bytes.size + NEWLINE_BYTES > retention.maxFileBytes) {
                close()
                rotate(retention)
            }
            // A summary file always opens with a session record. Rows whose session token has no session record in the
            // file (after a repair dropped a damaged one) stay in place and are simply unattributed.
            if (retention === summary && retention.currentSize == 0L && !isSessionStart(entry.line)) {
                writeLine(SpoolEntry(sessionStart.line(), spoolEpochNow()))
            }
            writeLine(entry)
        }

        fun close() {
            output?.close()
            output = null
            if (spooled.isNotEmpty()) {
                try {
                    spool?.appendEntries(spooled)
                } catch (_: Exception) {
                    // Best effort, as in writeLine: local retention is unaffected.
                } finally {
                    spooled.clear()
                }
            }
        }

        private fun writeLine(entry: SpoolEntry) {
            val bytes = entry.line.toByteArray(StandardCharsets.UTF_8)
            val stream = output ?: BufferedOutputStream(FileOutputStream(retention.current, true)).also { output = it }
            stream.write(bytes)
            stream.write(NEWLINE)
            retention.currentSize += bytes.size + NEWLINE_BYTES
            observeAnchor(entry.line)
            retention.currentSpan.include(wallClockOf(entry.line))
            // Rollup windows can contain activity from before consent or an earlier grant.
            if (!entry.line.startsWith("event=32 ") && !entry.line.startsWith("event=33 ")) spooled.add(entry)
        }
    }

    /**
     * Owner thread: writes the build-identity record and starts the rollup window of the current lifecycle, once.
     * The value source is read outside [lifecycleLock] (it may be slow), then the lifecycle is checked again under
     * the lock, immediately before anything is appended, so a disable that lands meanwhile writes nothing.
     * A failed write leaves the lifecycle unstarted; the next owner task retries it.
     */
    private fun beginRecordingOnOwner() {
        val owed = synchronized(lifecycleLock) { lifecycle?.takeUnless { it.started } } ?: return
        try {
            val line = sessionStart.line()
            synchronized(lifecycleLock) {
                if (lifecycle !== owed || owed.started || !enabled.get()) return
                repairRetainedFiles()
                appendLines(summary, listOf(SpoolEntry(line, spoolEpochNow())))
                owed.started = true
                owed.rollup?.startOnOwner(admitted.get(), dropped.get())
            }
            publish(null)
        } catch (_: Exception) {
            handleStorageFailure()
        }
    }

    /**
     * Owner thread, from a drain or an export: samples the started lifecycle's rollup (when due, or forced) and
     * appends the lines under [lifecycleLock], so recording turned off meanwhile writes nothing.
     */
    private fun sampleRollupOnOwner(forced: Boolean) {
        synchronized(lifecycleLock) {
            val current = lifecycle?.takeIf { it.started && enabled.get() } ?: return
            val rollup = current.rollup ?: return
            val lines = if (forced) {
                rollup.flushOnOwner(admitted.get(), dropped.get())
            } else {
                rollup.sampleIfDueOnOwner(admitted.get(), dropped.get())
            }
            if (lines.isEmpty()) return
            try {
                repairRetainedFiles()
                appendLines(summary, lines.map { SpoolEntry(it, spoolEpochNow()) })
                publish(null)
            } catch (_: Exception) {
                handleStorageFailure()
            }
        }
    }

    /** Test seam: hands [task] to the owner thread without blocking. Returns false when the owner's control queue rejects it. */
    @VisibleForTesting
    internal fun submitOwnerTask(task: () -> Unit): Boolean = submitOwner(task)

    private fun isSummaryRecord(line: String): Boolean = SUMMARY_PREFIXES.any { line.startsWith(it) }

    private fun isSessionStart(line: String): Boolean = line.startsWith(SESSION_START_PREFIX)

    /** Repairs retained files once on the owner, without creating a directory when logging is off. */
    private fun repairRetainedFiles() {
        if (repaired) return
        repaired = true
        if (!directory.isDirectory) {
            retentions.forEach(Retention::reset)
        } else {
            retentions.forEach(Retention::repair)
        }
        rescanSpans()
    }

    /** Owner thread: rebuilds the anchors and each retained file's time span from the repaired files. Once per repair, never per poll. */
    private fun rescanSpans() {
        anchors.clear()
        val files = retentions.map { Triple(it, linesOf(it.previous), linesOf(it.current)) }
        files.forEach { (_, previous, current) -> (previous + current).forEach(::observeAnchor) }
        files.forEach { (retention, previous, current) ->
            retention.previousSpan = spanOf(previous)
            retention.currentSpan = spanOf(current)
        }
        spansKnown = true
        retainedRange = retainedSpan()
    }

    private fun linesOf(file: File): List<String> =
        if (file.isFile) file.readLines(StandardCharsets.UTF_8).filter { RECORD_PATTERN.matches(it) } else emptyList()

    private fun spanOf(lines: List<String>): TimeSpan = TimeSpan().also { span -> lines.forEach { span.include(wallClockOf(it)) } }

    /** Owner thread: remembers the session's anchor when [line] is its session_start with a wall clock and elapsed time. */
    private fun observeAnchor(line: String) {
        if (!isSessionStart(line)) return
        val wallClock = sessionWallClock(line) ?: return
        val elapsed = elapsedOf(line) ?: return
        anchors[sessionToken(line)] = SessionAnchor(wallClock, elapsed)
    }

    /** The wall-clock estimate of [line] from its session's anchor, or null when that session has no anchor. */
    private fun wallClockOf(line: String): Long? {
        val anchor = anchors[sessionToken(line)] ?: return null
        val elapsed = elapsedOf(line) ?: return null
        return anchor.wallClockMs + (elapsed - anchor.elapsedMs)
    }

    private fun retainedSpan(): Pair<Long, Long>? {
        if (!spansKnown) return null
        return retentions
            .fold(TimeSpan()) { span, retention -> span.merged(retention.previousSpan).merged(retention.currentSpan) }
            .range()
    }

    /** The spool epoch a record written now belongs to. Records admitted without a spool carry 0. */
    private fun spoolEpochNow(): Long = spool?.epoch() ?: 0L

    private fun repairFile(file: File, maxFileBytes: Long): Long {
        if (!file.isFile) return 0
        val records = ArrayDeque<ByteArray>()
        var total = 0L
        var repairNeeded = file.length() > maxFileBytes
        BufferedInputStream(file.inputStream()).use { input ->
            val line = ArrayList<Byte>(MAX_RECORD_BYTES)
            var oversized = false
            while (true) {
                when (val value = input.read()) {
                    -1 -> break // A non-newline-terminated tail is deliberately discarded.
                    NEWLINE[0].toInt() -> {
                        if (!oversized) {
                            val bytes = line.toByteArray()
                            val text = String(bytes, StandardCharsets.UTF_8)
                            if (bytes.size + NEWLINE_BYTES <= MAX_RECORD_BYTES && RECORD_PATTERN.matches(text)) {
                                while (total + bytes.size + NEWLINE_BYTES > maxFileBytes && records.isNotEmpty()) {
                                    total -= records.removeFirst().size + NEWLINE_BYTES
                                    repairNeeded = true
                                }
                                if (bytes.size + NEWLINE_BYTES <= maxFileBytes) {
                                    records.addLast(bytes)
                                    total += bytes.size + NEWLINE_BYTES
                                }
                            } else repairNeeded = true
                        } else {
                            repairNeeded = true
                        }
                        line.clear()
                        oversized = false
                    }
                    else -> if (line.size < MAX_RECORD_BYTES) line += value.toByte() else oversized = true
                }
            }
            if (line.isNotEmpty() || oversized) repairNeeded = true
        }
        if (repairNeeded) {
            FileOutputStream(file, false).buffered().use { output ->
                records.forEach { bytes -> output.write(bytes); output.write(NEWLINE) }
            }
        }
        return total
    }

    private fun rotate(retention: Retention) {
        val previous = retention.previous
        if (previous.exists() && !previous.delete()) {
            refreshRetainedSizes()
            throw IllegalStateException("unable to rotate diagnostics")
        }
        retention.previousSize = 0
        val current = retention.current
        if (current.exists() && !current.renameTo(previous)) {
            refreshRetainedSizes()
            throw IllegalStateException("unable to rotate diagnostics")
        }
        retention.previousSize = retention.currentSize
        retention.currentSize = 0
        retention.previousSpan = retention.currentSpan
        retention.currentSpan = TimeSpan()
    }

    private fun createSnapshot(): Uri? {
        var snapshot: File? = null
        return try {
            if (!shareDirectory.exists() && !shareDirectory.mkdirs()) throw IllegalStateException("share directory unavailable")
            if (shareDirectory.listFiles()?.any { !it.delete() } == true) throw IllegalStateException("unable to clear prior snapshots")
            val outputFile = File(shareDirectory, "diagnostics-${UUID.randomUUID()}.log.txt")
            snapshot = outputFile
            var remaining = MAX_TOTAL_BYTES
            BufferedOutputStream(FileOutputStream(outputFile)).use { output ->
                remaining -= write(output, headerLine().toByteArray(StandardCharsets.UTF_8), remaining)
                remaining -= write(output, NEWLINE, remaining)
                remaining -= write(output, stateRecord().toByteArray(StandardCharsets.UTF_8), remaining)
                remaining -= write(output, NEWLINE, remaining)
                copyRetainedRecords(output, remaining)
            }
            uriFactory(outputFile)
        } catch (_: Exception) {
            snapshot?.delete()
            publish(DiagnosticsError.EXPORT)
            null
        }
    }

    /** Summary records (oldest first) are reserved before the newest detail records that fit in what remains. */
    private fun copyRetainedRecords(output: BufferedOutputStream, remaining: Long) {
        selectExportRecords(readRecords(summary), readRecords(detail), remaining).forEach { bytes ->
            output.write(bytes)
            output.write(NEWLINE)
        }
    }

    private fun readRecords(retention: Retention): List<ByteArray> {
        val records = ArrayList<ByteArray>()
        retention.files().forEach { file ->
            file.forEachLine { line ->
                val bytes = line.toByteArray(StandardCharsets.UTF_8)
                if (RECORD_PATTERN.matches(line) && bytes.size + NEWLINE_BYTES <= MAX_RECORD_BYTES) records += bytes
            }
        }
        return records
    }

    private fun deleteContents(folder: File): Boolean {
        if (!folder.exists()) return false
        val files = folder.listFiles() ?: return true
        var failed = false
        files.forEach { if (!it.delete()) failed = true }
        return failed
    }

    private fun publish(error: DiagnosticsError?) {
        retainedRange = retainedSpan()
        onState(retainedBytes, dropped.get(), error)
    }
    /** The static header plus the live typing cause table; the table is omitted if the binding is unavailable. */
    private fun headerLine(): String = HEADER + liveTypingCauseTable()

    private fun liveTypingCauseTable(): String = try {
        causeNames().joinToString(",", prefix = " live_typing_causes=") { "${it.code}:${it.name}" }
    } catch (_: Exception) {
        ""
    } catch (_: LinkageError) {
        ""
    }

    private fun stateRecord(): String = "event=24 session=0 timestamp_ms=0 trace=0 34=${dropped.get()} 35=${if (enabled.get()) 1 else 0}"
    private fun handleStorageFailure() {
        repaired = false
        refreshRetainedSizes()
        publish(DiagnosticsError.STORAGE)
    }
    private fun refreshRetainedSizes() {
        spansKnown = false
        retentions.forEach(Retention::measure)
    }
    private fun write(output: BufferedOutputStream, bytes: ByteArray, remaining: Long): Int {
        val count = minOf(bytes.size.toLong(), remaining).toInt()
        output.write(bytes, 0, count)
        return count
    }

    /**
     * Every owner task ends by servicing an unstarted lifecycle. A lifecycle whose hand-off was rejected is then
     * started by the work already queued, so no further record is needed. The check is a no-op when nothing is owed.
     */
    private fun submitOwner(task: () -> Unit): Boolean = try {
        owner.execute {
            try {
                task()
            } finally {
                beginRecordingOnOwner()
            }
        }
        true
    } catch (_: RejectedExecutionException) {
        false
    }

    private suspend fun <T> onOwner(block: () -> T): T = suspendCancellableCoroutine { continuation ->
        if (!submitOwner { runCatching(block).onSuccess(continuation::resume).onFailure(continuation::resumeWithException) }) {
            continuation.resumeWithException(RejectedExecutionException("diagnostics writer unavailable"))
        }
    }

    /** Wall-clock bounds of one file's records. A record whose session has no anchor makes the span unknown. */
    private class TimeSpan {
        private var oldestMs: Long? = null
        private var newestMs: Long? = null
        private var unknown = false

        fun include(wallClockMs: Long?) {
            if (wallClockMs == null) {
                unknown = true
                return
            }
            oldestMs = minOf(oldestMs ?: wallClockMs, wallClockMs)
            newestMs = maxOf(newestMs ?: wallClockMs, wallClockMs)
        }

        fun merged(other: TimeSpan): TimeSpan {
            val combined = TimeSpan()
            combined.oldestMs = listOfNotNull(oldestMs, other.oldestMs).minOrNull()
            combined.newestMs = listOfNotNull(newestMs, other.newestMs).maxOrNull()
            combined.unknown = unknown || other.unknown
            return combined
        }

        /** The bounds, or null when nothing is held or any held record is unanchored. */
        fun range(): Pair<Long, Long>? {
            val oldest = oldestMs ?: return null
            val newest = newestMs ?: return null
            return if (unknown) null else oldest to newest
        }
    }

    companion object {
        private const val QUEUE_CAPACITY = 256
        private const val CONTROL_QUEUE_CAPACITY = 8
        private const val BATCH_SIZE = 64
        /** Two detail files plus two summary files: 2 x 1792 KiB + 2 x 256 KiB = [MAX_TOTAL_BYTES]. */
        private const val DETAIL_FILE_BYTES = 1792 * 1024L
        private const val SUMMARY_FILE_BYTES = 256 * 1024L
        private const val MAX_TOTAL_BYTES = 4 * 1024 * 1024L
        private const val IDLE_TIMEOUT_SECONDS = 1L
        private const val CURRENT_FILE = "current.log"
        private const val PREVIOUS_FILE = "previous.log"
        private const val SUMMARY_CURRENT_FILE = "summary-current.log"
        private const val SUMMARY_PREVIOUS_FILE = "summary-previous.log"
        private const val NEWLINE_BYTES = 1
        private const val MAX_REPORT_DETAIL_RECORDS = 3000
        private const val MAX_REPORT_LINES = 3_500
        private const val REPORT_BYTES = 384 * 1024
        private const val SESSION_START_PREFIX = "event=31 "
        private val SUMMARY_PREFIXES = listOf("event=31 ", "event=32 ", "event=33 ")
        private val NEWLINE = byteArrayOf('\n'.code.toByte())
        @VisibleForTesting const val MAX_RECORD_BYTES = 512

        /**
         * Export selection within [budget] bytes: summary records are reserved first and lose their oldest entries
         * only if they alone exceed the budget; detail records then fill what remains, newest kept.
         */
        @VisibleForTesting
        internal fun selectExportRecords(summary: List<ByteArray>, detail: List<ByteArray>, budget: Long): List<ByteArray> {
            val summaryKept = newestWithin(summary, budget)
            return summaryKept + newestWithin(detail, budget - summaryKept.sumOf { it.size + NEWLINE_BYTES })
        }

        private fun newestWithin(records: List<ByteArray>, budget: Long): List<ByteArray> {
            var total = records.sumOf { it.size + NEWLINE_BYTES }.toLong()
            var first = 0
            while (total > budget && first < records.size) {
                total -= records[first].size + NEWLINE_BYTES
                first += 1
            }
            return records.subList(first, records.size)
        }
        private const val SESSION_WALL_CLOCK_FIELD = "74"

        private class SessionAnchor(val wallClockMs: Long, val elapsedMs: Long)

        private fun sessionToken(line: String): String = line.substringAfter(" session=").substringBefore(' ')

        private fun elapsedOf(line: String): Long? = line.substringAfter(" timestamp_ms=").substringBefore(' ').toLongOrNull()

        private fun sessionWallClock(line: String): Long? = line.split(' ').drop(4)
            .firstOrNull { it.startsWith("$SESSION_WALL_CLOCK_FIELD=") }?.substringAfter('=')?.toLongOrNull()

        /** The latest session_start with a wall clock, per session token, across every retained file. */
        private fun sessionAnchors(lines: List<String>): Map<String, SessionAnchor> {
            val anchors = HashMap<String, SessionAnchor>()
            lines.forEach { line ->
                val wallClock = sessionWallClock(line)
                val elapsed = elapsedOf(line)
                if (line.startsWith(SESSION_START_PREFIX) && wallClock != null && elapsed != null) {
                    anchors[sessionToken(line)] = SessionAnchor(wallClock, elapsed)
                }
            }
            return anchors
        }

        /**
         * Wall-clock estimate for each line of one retained file, walked in file order. An anchored line takes its
         * session's wall clock plus the in-session elapsed delta; any other line inherits the previous estimate.
         */
        private fun wallClockEstimates(lines: List<String>, anchors: Map<String, SessionAnchor>): LongArray {
            var previous = Long.MIN_VALUE
            return LongArray(lines.size) { index ->
                val line = lines[index]
                val anchor = anchors[sessionToken(line)]
                val elapsed = elapsedOf(line)
                if (anchor != null && elapsed != null) previous = anchor.wallClockMs + (elapsed - anchor.elapsedMs)
                previous
            }
        }

        @VisibleForTesting val RECORD_PATTERN = Regex("event=\\d+ session=\\d+ timestamp_ms=\\d+ trace=\\d+(?: \\d+=-?\\d+)*")
        private val HEADER = "schema=3 version=${BuildConfig.VERSION_NAME}/${BuildConfig.VERSION_CODE} source=${BuildConfig.PEPPY_SOURCE_COMMIT} dirty=${BuildConfig.PEPPY_SOURCE_DIRTY_STATE} diff_sha256=${BuildConfig.PEPPY_SOURCE_DIFF_SHA256} nativeProfile=${BuildConfig.PEPPY_NATIVE_PROFILE} events=1:observer_hint,2:observer_dispatch,3:capture_enqueue,4:capture_start,5:capture_end,6:capture_retry,7:capture_continuation,8:capture_plan,9:capture_summary,10:provider_query,11:native_open,12:gateway_enqueue,13:gateway_start,14:gateway_end,15:gateway_phase,16:http_request,17:outbox_ack,18:capture_progress,19:native_call,20:gateway_progress(rows=live_received,pending=snapshot_received,processed=applied_quarantine_drained_superseded,count=uploaded,remaining=snapshot_remaining,ready=contacts_ready,backfill_pending=local_backfill_pending),21:contact_progress(more=more_contact_work),22:socket_state(rows=ready_frames,captured=event_frames,processed=resync_frames,pending=other_frames),23:notification_progress(rows=active,processed=reconciled,count=dismissed),24:diagnostic_state,25:mms_capture_pass(fields=rows,processed,captured,pending,unavailable,provider_reads,provider_failures,page_queries,provider_duration_ms,provider_cpu_ms,budget_exhausted,more,reason,provider_failure_high_water_page,provider_failure_row_read,provider_failure_part_text_read,provider_failure_part_copy,provider_failure_security,provider_failure_io,provider_failure_state_argument,provider_failure_other,provider_failure_provider,recheck_verified,recheck_progress,recheck_awaiting_provider,recheck_unchanged_unavailable,recheck_unchanged_part_unavailable,recheck_transient_failure,recheck_provider_changed,recheck_feedback_failed,recheck_identity_mismatch,pause),26:phone_read_pass(fields=outcome,provider_reads,rows,provider_duration_ms) fields=1:trace_id,2:parent_id,3:enqueued_ms,4:delay_ms,5:attempt,6:duration_ms,7:cpu_ms,8:success,9:source,10:captured,11:pending,12:unavailable,13:paused,14:more,15:provider_error,16:core_error,17:imported,18:rows,19:count,20:phase,21:method,22:route,23:status,24:request_bytes,25:response_bytes,26:cold,28:outcome,29:reason,30:processed,31:advanced,32:wrapped,33:budget_exhausted,34:dropped,35:enabled,36:stage,37:remaining,38:backfill_pending,39:ready,40:provider_reads,41:provider_failures,42:page_queries,43:provider_duration_ms,44:provider_cpu_ms,45:provider_failure_high_water_page,46:provider_failure_row_read,47:provider_failure_part_text_read,48:provider_failure_part_copy,49:provider_failure_security,50:provider_failure_io,51:provider_failure_state_argument,52:provider_failure_other,53:recheck_verified,54:recheck_progress,55:recheck_awaiting_provider,56:recheck_unchanged_unavailable,57:recheck_unchanged_part_unavailable,58:recheck_transient_failure,59:recheck_provider_changed,60:provider_failure_provider,61:recheck_feedback_failed,62:recheck_identity_mismatch,63:pause,64:mark_read_attempted,65:mark_read_sent,66:mark_read_canceled,67:mark_read_failed,68:version_code,69:source_commit_prefix,70:source_dirty,71:distribution,72:native_profile,73:link_included,74:wall_clock_ms,75:uptime_ms,78:window_ms,79:awake_ms,80:process_cpu_ms,81:uid_rx_bytes,82:uid_tx_bytes,89:records_accepted,90:kind,91:key,92:rpc_entered,93:trigger,94:index_outcome,95:progress stages=1:sms_live,2:sms_history,3:sms_recheck,4:sms_reconciliation,5:mms,6:gateway,7:contact_full,8:contact_incremental,9:socket,10:notification,11:mms_high_water,12:mms_migrate,13:mms_plans,14:mms_scan_page,15:mms_recheck_selection_unclassified,16:mms_recheck_attempts reasons=0:unknown,1:more,2:hint,3:budget,4:provider_error,5:core_error,6:complete,7:connected,8:reconnecting,9:locked"
            .plus(" gateway_progress phase=20:mms_cleanup(count=marked,processed=unlinked,pending=pending_unlink) gateway_phase_core_error=1:transport_io,2:json,3:invalid_request,4:conflict,5:snapshot_too_large,9:other_mobile_bindings,10:other phone_read_outcomes=1:skipped_no_candidate,2:skipped_unchanged,3:no_match,4:blocked,5:acted,6:error,7:completed_only")
            .plus(" mms_hint_failure(event=18,stage=5,reason=5) count=1:enqueue,2:recovery,3:postprocess,4:capture")
            .plus(" mms_pause=0:none,1:absolute_recovery_capacity,2:recovery_capacity,3:local_capacity,4:remote_storage")
            .plus(" 27:gm_link 28:rcs_sweep(rows=considered,count=skipped,processed=complete,pending=incomplete,unavailable=aborted,page_queries=pages) 29:live_typing(reason=cause,count=delta)")
            .plus(" 30:notification_mark_read_pass(attempted=64,sent=65,canceled=66,failed=67)")
            .plus(" gateway_enqueue(reason=cause) gateway_enqueue_causes=1:socket_ready,2:socket_event,3:socket_resync,4:relay_wake,5:notification_listener,6:notification_reconcile,7:sms_receiver,8:sms_capture,9:mms_capture,10:history_control,11:worker_continuation,12:reachability,13:unlock,14:settings,15:enrollment,16:rcs_link,17:rcs_receive,18:rcs_media,19:rcs_send,20:rcs_refusal,21:contact_sync,22:mms_callback,23:boot,24:foreground,25:notification_removed,26:rcs_reaction_capability,27:rcs_reaction_receive,28:rcs_group_member_capability,29:rcs_group_member_result,30:rcs_group_name_capability,31:rcs_group_name_result,32:rcs_read,33:rcs_reaction_result,34:rcs_bootstrap")
            .plus(" gateway_phases=28:rcs_reads")
            .plus(" http_routes=1:capabilities,2:compaction_capability,3:events,4:snapshot,5:snapshot_records,6:vault,7:attachments,8:other,9:snapshot_manifest")
            .plus(" 31:session_start(version_code,source_commit_prefix,source_dirty,distribution,native_profile,link_included,wall_clock_ms,uptime_ms)")
            .plus(" 32:rollup_sample(window_ms=elapsed_since_previous_sample,awake_ms=uptime_delta,process_cpu_ms=cpu_delta,uid_rx_bytes=rx_delta_or_-1_unsupported,uid_tx_bytes=tx_delta_or_-1_unsupported,records_accepted,dropped)")
            .plus(" 33:rollup_count(kind=rollup_kinds,key=per_kind_key,count,duration_ms,cpu_ms,request_bytes,response_bytes)")
            .plus(" 34:link_readiness(trigger=link_readiness_triggers,index_outcome=index_outcomes,duration_ms,success)")
            .plus(" 35:carrier_dispatch(transport,submitted,refused,waiting) 36:carrier_dispatch_wait(transport,reason,count) carrier_dispatch_fields=96:transport,97:submitted,98:refused,99:waiting carrier_transports=1:sms,2:mms")
            .plus(" carrier_dispatch_waiting=deferred_or_without_usable_permit")
            .plus(" carrier_wait_reasons=1:permission_missing,2:route_unresolved,3:mms_disabled,4:earlier_in_thread,5:pdu_unavailable,6:body_unreadable,7:preparation_failed,8:route_changed,9:effect_not_permitted,10:permit_invalid,11:already_attempted,12:not_received,13:stale_epoch,14:epoch_not_active,15:media_unavailable,16:historical,17:cancellation_requested,18:restore_guarded,19:route_unavailable,20:unknown_route,21:mapping_unproven,22:carrier_only_proof_unavailable,23:group_members_changed,24:group_update_required,25:group_withdrawn,26:group_create_unconfirmed,27:group_create_not_rcs,28:group_create_pending,29:rule_held")
            .plus(" note=summary_records_31-33_precede_detail_records_in_an_export_so_timestamp_ms_is_not_monotonic_across_that_boundary")
            .plus(" rollup_kinds=1:enqueue_cause,2:http_route,3:gm_link_reason,4:gateway_phase,5:thread_group")
            .plus(" thread_groups=1:main,2:kotlin_default_dispatcher,3:notification_listener,4:okhttp,5:executor_pool,6:unnamed_native,7:runtime,8:binder,9:work_manager,10:other")
            .plus(" link_readiness_triggers=1:link_event,2:retry_timer,3:other")
            .plus(" index_outcomes=0:unknown,1:reused,2:adopted,3:scanned,4:failed")
            .plus(" gm_link_reasons=conversation_refresh(381:probe_miss_load_failed,382:probe_miss_empty_page,383:probe_miss_identified_missing,384:probe_miss_identified_last_message,385:probe_miss_identified_participants,386:probe_miss_identified_other,387:probe_miss_unidentified_missing,388:probe_miss_unidentified_multiplicity,389:probe_miss_ceiling_expired,390:probe_dedup_would_match,391:superseded_retry) sweep_refusal(392:runtime_unavailable,393:rpc_busy,394:verification_unavailable,395:index_incomplete,396:pending_events,397:conversation_missing,398:conversation_unsupported_type,399:token_invalid,400:rpc_failed,401:bridge_failed,402:other) group_send(403:carrier_route,405:carrier_route_budget,464:rule_held) direct_send(465:rule_held) send_pending(404:group_unproven) receive(406:live_dropped_conversation_missing,407:live_dropped_unsupported_type,408:live_dropped_verification_unavailable,409:live_dropped_index_incomplete,410:live_dropped_pending_events,418:live_dropped_conversation_id_empty,479:upgrade_tombstone_ignored) conversation_scan(411:identified,412:unidentified) sweep(413:owned_indexed,414:owned_unindexed) bootstrap(415:no_candidates,416:stopped,417:all_owned,478:unresolved_unanchored,480:unresolved_deferred,481:unresolved_dormant,482:create_no_recent_records,483:created) group_member(419:pending_failed,420:begin_failed,421:refused,422:owner_not_current,423:prepare_failed,424:prepare_busy,425:prepare_members_changed,426:prepare_already_member,427:prepare_not_member,428:prepare_refused,429:owner_changed,430:commit_failed,431:done,432:commit_not_done,433:commit_rejected,434:commit_expired,435:outcome_unknown,436:attempt_failed,437:record_failed,438:refresh_marker_failed,439:release_failed,440:fences_released,441:capability_failed,442:commit_not_entered) group_name(443:pending_failed,444:begin_failed,445:refused,446:owner_not_current,447:prepare_failed,448:prepare_busy,449:prepare_refused,450:owner_changed,451:commit_failed,452:done,453:commit_rejected,454:commit_expired,455:outcome_unknown,456:attempt_failed,457:record_failed,458:settle_failed,459:capability_failed,460:commit_not_entered) read(466:marked,467:already_read,468:not_latest,469:not_latest_from_me,470:busy,471:unavailable,472:rejected,473:outcome_unknown,474:dropped,475:markers,476:markers_taken,477:markers_applied)")
    }
}
