package dev.peppy.mobile.diagnostics

import android.provider.OpenableColumns
import androidx.core.content.FileProvider
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.gateway.GatewayHttpRoute
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.BuildConfig
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.liveTypingCauseNames


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsLogTest {
    private val context = ApplicationProvider.getApplicationContext<android.content.Context>()
    private val retainedDirectory = File(context.noBackupFilesDir, "diagnostics")
    private val shareDirectory = File(context.cacheDir, "diagnostics-share")
    private val spoolDirectory = File(context.cacheDir, "diagnostics-spool-test")
    private val anchorWallClockMs = 1_700_000_000_000L
    private val queuedRecord = "event=1 session=7 timestamp_ms=3000 trace=0"

    @Test fun preConsentRollupCountersStayLocalWhenSampledAfterGrant() = runBlocking {
        val spool = DiagnosticsUploadSpool(spoolDirectory)
        val log = DiagnosticsLog(context, spool = spool, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        SyncDiagnostics.withTestConfiguration(
            enabled = true,
            clock = { 1_000L },
            cpuMs = { 0L },
            sink = log::record,
            rollup = true,
        ) {
            log.setEnabled(true)
            runBlocking { log.readRetainedReportLines() }
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_ENQUEUE, SyncTraceField.REASON to 3L)
            spool.setActive(true)
            runBlocking { log.export() }
            val local = File(retainedDirectory, "summary-current.log").readLines()
            assertTrue(local.any { it.startsWith("event=33 ") && it.contains(" 91=3 ") })
            assertFalse(spool.peekBatch().any { it.startsWith("event=32 ") || it.startsWith("event=33 ") })
        }
    }

    @Test fun reportSharesBudgetsAndPreservesOldSessionAnchor() = runBlocking {
        retainedDirectory.mkdirs()
        val anchor = "event=31 session=7 timestamp_ms=1 trace=0 74=1000"
        val padding = (1..8).joinToString("") { " $it=123456789" }
        File(retainedDirectory, "summary-current.log").bufferedWriter().use { out ->
            out.appendLine(anchor)
            repeat(1800) { out.appendLine("event=32 session=7 timestamp_ms=${it + 2} trace=0$padding") }
        }
        File(retainedDirectory, "current.log").bufferedWriter().use { out ->
            repeat(3000) { out.appendLine("event=1 session=7 timestamp_ms=${it + 2000} trace=0$padding") }
        }
        val log = DiagnosticsLog(context) { _, _, _ -> }
        val lines = log.readRetainedReportLines()
        assertTrue(lines.size <= 3500)
        assertTrue(lines.sumOf { it.toByteArray(Charsets.UTF_8).size + 1 } <= 384 * 1024)
        assertTrue(lines.contains(anchor))
        assertTrue(lines.any { it.startsWith("event=24 ") })
    }

    @Test fun reportCountsStateWithinLineLimit() = runBlocking {
        retainedDirectory.mkdirs()
        File(retainedDirectory, "summary-current.log").bufferedWriter().use { out ->
            out.appendLine("event=31 session=7 timestamp_ms=1 trace=0 74=1000")
            repeat(1000) { out.appendLine("event=32 session=7 timestamp_ms=$it trace=0") }
        }
        File(retainedDirectory, "current.log").bufferedWriter().use { out ->
            repeat(3000) { out.appendLine("event=1 session=7 timestamp_ms=$it trace=0") }
        }
        val log = DiagnosticsLog(context) { _, _, _ -> }
        assertEquals(3500, log.readRetainedReportLines().size)
    }

    @Test fun postRebootRecordsOutrankOlderSessionWithHigherElapsedTime() = runBlocking {
        retainedDirectory.mkdirs()
        val padding = (1..8).joinToString("") { " $it=123456789" }
        File(retainedDirectory, "summary-current.log").writeText(
            "event=31 session=7 timestamp_ms=999999999 trace=0 74=1000\n" +
                "event=31 session=8 timestamp_ms=100 trace=0 74=5000000\n",
        )
        File(retainedDirectory, "current.log").bufferedWriter().use { out ->
            repeat(2000) { out.appendLine("event=1 session=7 timestamp_ms=${999_999_999 + it} trace=$it$padding") }
            repeat(2000) { out.appendLine("event=1 session=8 timestamp_ms=${100 + it} trace=$it$padding") }
        }
        val log = DiagnosticsLog(context) { _, _, _ -> }

        val lines = log.readRetainedReportLines()

        assertTrue(lines.sumOf { it.toByteArray(Charsets.UTF_8).size + 1 } <= 384 * 1024)
        (0 until 2000).forEach { assertTrue(lines.contains("event=1 session=8 timestamp_ms=${100 + it} trace=$it$padding")) }
    }

    @Before fun resetFileProviderCache() {
        val cacheField = FileProvider::class.java.getDeclaredField("sCache").apply { isAccessible = true }
        val cache = cacheField.get(null) as MutableMap<*, *>
        synchronized(cache) { cache.clear() }
    }

    @After fun cleanUp() {
        retainedDirectory.deleteRecursively()
        shareDirectory.deleteRecursively()
        spoolDirectory.deleteRecursively()
    }

    @Test fun disabledLoggerDoesNotCreateRetainedDirectory() {
        val log = DiagnosticsLog(context) { _, _, _ -> }

        log.setEnabled(false)
        log.record(record())

        assertFalse(retainedDirectory.exists())
    }

    @Test fun startupOffPublishesExistingRetainedBytesWithoutCreatingFiles() {
        retainedDirectory.mkdirs()
        File(retainedDirectory, "current.log").writeText("${record()}\n")
        val published = CountDownLatch(1)
        var bytes = 0L
        val log = DiagnosticsLog(context) { size, _, _ -> bytes = size; published.countDown() }

        log.initialize()

        assertTrue(published.await(2, TimeUnit.SECONDS))
        assertEquals(File(retainedDirectory, "current.log").length(), bytes)
    }

    @Test fun cleanStartupDoesNotRewriteBoundedCompleteRetainedFiles() {
        retainedDirectory.mkdirs()
        val current = File(retainedDirectory, "current.log")
        val content = "${record()}\n"
        current.writeText(content)
        val originalModified = 1_700_000_000_000L
        assertTrue(current.setLastModified(originalModified))
        val published = CountDownLatch(1)
        val log = DiagnosticsLog(context) { _, _, _ -> published.countDown() }

        log.initialize()

        assertTrue(published.await(2, TimeUnit.SECONDS))
        assertEquals(content, current.readText())
        assertEquals(originalModified, current.lastModified())
    }

    @Test fun nearBoundaryBatchRotatesWithoutDeletingRetainedHistory() = runBlocking {
        retainedDirectory.mkdirs()
        val old = record(1, " 30=111")
        File(retainedDirectory, "current.log").writeText(("$old\n").repeat(2 * 1024 * 1024 / (old.length + 1)))
        val log = DiagnosticsLog(context) { _, _, _ -> }
        log.setEnabled(true)
        log.record(record(2, " 30=222"))

        log.export()

        val retained = retainedDirectory.listFiles().orEmpty().map(File::getName).toSet()
        assertEquals(setOf("current.log", "previous.log", "summary-current.log"), retained)
        assertTrue(File(retainedDirectory, "current.log").length() <= 1792L * 1024)
        assertTrue(File(retainedDirectory, "previous.log").length() <= 1792L * 1024)
        assertTrue(File(retainedDirectory, "previous.log").readText().contains(old))
    }

    @Test fun startupRepairKeepsNewestCompleteRecordsWithinFourMiB() = runBlocking {
        retainedDirectory.mkdirs()
        writeOversize(File(retainedDirectory, "previous.log"), 1)
        writeOversize(File(retainedDirectory, "current.log"), 2)
        val log = DiagnosticsLog(context, { file -> android.net.Uri.fromFile(file) }) { _, _, _ -> }

        val uri = log.export()

        assertNotNull(uri)
        assertTrue(retainedDirectory.listFiles().orEmpty().sumOf(File::length) <= 4L * 1024 * 1024)
        assertTrue(File(retainedDirectory, "current.log").readText().contains(" 30=24499"))
    }

    @Test fun validLookingUnterminatedTailIsDiscardedInsteadOfJoinedToNextRecord() = runBlocking {
        retainedDirectory.mkdirs()
        File(retainedDirectory, "current.log").writeText("${record(1)}\n${record(2)}")
        val log = DiagnosticsLog(context) { _, _, _ -> }

        log.export()

        val repaired = File(retainedDirectory, "current.log").readLines()
        assertEquals(listOf(record(1)), repaired)
    }

    @Test fun exportFlushesMoreThanOneWriterBatchAndUsesInjectedUniqueUris() = runBlocking {
        val snapshots = mutableListOf<File>()
        val log = DiagnosticsLog(context, { file -> snapshots += file; android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)
        repeat(128) { log.record(record(1, " 30=$it")) }

        val first = log.export()
        val second = log.export()

        assertNotNull(first)
        assertNotNull(second)
        assertEquals(2, snapshots.size)
        assertFalse(snapshots[0].name == snapshots[1].name)
        assertTrue(snapshots[1].readLines().count { it.startsWith("event=") } >= 128)
        assertTrue(snapshots[1].readLines().any { it.startsWith("event=24 ") && it.contains(" 34=") && it.contains(" 35=") })
    }

    @Test fun exportHeaderDocumentsLiveTypingEventAndCauseTable() = runBlocking {
        var snapshot: File? = null
        val log = DiagnosticsLog(context, { file -> snapshot = file; android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)

        assertNotNull(log.export())

        val header = requireNotNull(snapshot).readLines().first()
        assertTrue(header.contains(" 29:live_typing(reason=cause,count=delta)"))
        val causes = liveTypingCauseNames().joinToString(",", prefix = "live_typing_causes=") { "${it.code}:${it.name}" }
        assertTrue(header.contains(" $causes"))
        assertTrue(header.contains("live_typing_causes=1:seal_started,2:seal_stopped,3:seal_sharing_off"))
    }

    @Test fun exportSucceedsWithoutCauseTableWhenTheBindingThrows() = runBlocking {
        var snapshot: File? = null
        val log = DiagnosticsLog(
            context,
            { file -> snapshot = file; android.net.Uri.fromFile(file) },
            { error("binding unavailable") },
        ) { _, _, _ -> }
        log.setEnabled(true)

        assertNotNull(log.export())

        val header = requireNotNull(snapshot).readLines().first()
        assertTrue(header.startsWith("schema=3 "))
        assertTrue(header.contains(" 29:live_typing(reason=cause,count=delta)"))
        assertFalse(header.contains("live_typing_causes="))
    }

    @Test fun exportHeaderDocumentsTheAdditiveMmsCapturePassSchema() = runBlocking {
        var snapshot: File? = null
        val log = DiagnosticsLog(context, { file -> snapshot = file; android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)

        assertNotNull(log.export())

        val lines = requireNotNull(snapshot).readLines()
        val header = lines.first()
        assertTrue(header.startsWith("schema=3 "))
        assertTrue(header.contains("25:mms_capture_pass"))
        assertTrue(header.contains("26:phone_read_pass"))
        assertTrue(header.contains("27:gm_link"))
        assertTrue(header.contains("28:rcs_sweep(rows=considered,count=skipped,processed=complete,pending=incomplete,unavailable=aborted,page_queries=pages)"))
        assertTrue(header.contains("35:carrier_dispatch"))
        assertTrue(header.contains("36:carrier_dispatch_wait"))
        assertTrue(header.contains("96:transport,97:submitted,98:refused,99:waiting"))
        assertTrue(header.contains("22:carrier_only_proof_unavailable"))
        assertTrue(header.contains("403:carrier_route"))
        assertTrue(header.contains("404:group_unproven"))
        assertTrue(header.contains("405:carrier_route_budget"))
        listOf("406:live_dropped_conversation_missing", "407:live_dropped_unsupported_type",
            "408:live_dropped_verification_unavailable", "409:live_dropped_index_incomplete",
            "410:live_dropped_pending_events", "411:identified", "412:unidentified",
            "413:owned_indexed", "414:owned_unindexed", "415:no_candidates",
            "416:stopped", "417:all_owned", "478:unresolved_unanchored", "418:live_dropped_conversation_id_empty",
            "479:upgrade_tombstone_ignored", "480:unresolved_deferred", "481:unresolved_dormant",
            "482:create_no_recent_records", "483:created").forEach {
            assertTrue(header.contains(it))
        }
        assertTrue(header.contains("gateway_enqueue(reason=cause)"))
        val routes = GatewayHttpRoute.entries.joinToString(",") { "${it.code}:${it.name.lowercase()}" }
        assertTrue(header.contains("http_routes=$routes"))
        val causes = GatewayEnqueueCause.entries.joinToString(",") { "${it.code}:${it.name.lowercase()}" }
        assertTrue(header.contains("gateway_enqueue_causes=$causes"))
        assertTrue(header.contains("32:rcs_read"))
        assertTrue(header.contains("33:rcs_reaction_result"))
        assertTrue(header.contains("34:rcs_bootstrap"))
        assertTrue(header.contains("gateway_phases=28:rcs_reads"))
        assertTrue(header.contains("read(466:marked,467:already_read,468:not_latest,469:not_latest_from_me,470:busy,471:unavailable,472:rejected,473:outcome_unknown,474:dropped,475:markers,476:markers_taken,477:markers_applied)"))
        assertTrue(header.contains("28:rcs_group_member_capability,29:rcs_group_member_result"))
        val memberChangeCodes = (419..442).zip(listOf(
            "pending_failed", "begin_failed", "refused", "owner_not_current", "prepare_failed", "prepare_busy",
            "prepare_members_changed", "prepare_already_member", "prepare_not_member", "prepare_refused", "owner_changed",
            "commit_failed", "done", "commit_not_done", "commit_rejected", "commit_expired", "outcome_unknown",
            "attempt_failed", "record_failed", "refresh_marker_failed", "release_failed", "fences_released", "capability_failed",
            "commit_not_entered",
        )).joinToString(",") { (code, name) -> "$code:$name" }
        assertTrue(header.contains("group_member($memberChangeCodes)"))
        assertTrue(header.contains("30:rcs_group_name_capability,31:rcs_group_name_result"))
        val nameChangeCodes = (443..460).zip(listOf(
            "pending_failed", "begin_failed", "refused", "owner_not_current", "prepare_failed", "prepare_busy",
            "prepare_refused", "owner_changed", "commit_failed", "done", "commit_rejected", "commit_expired",
            "outcome_unknown", "attempt_failed", "record_failed", "settle_failed", "capability_failed", "commit_not_entered",
        )).joinToString(",") { (code, name) -> "$code:$name" }
        assertTrue(header.contains("group_name($nameChangeCodes)"))
        assertTrue(header.contains("40:provider_reads"))
        assertTrue(header.contains("45:provider_failure_high_water_page"))
        assertTrue(header.contains("59:recheck_provider_changed"))
        assertTrue(header.contains("60:provider_failure_provider"))
        assertTrue(header.contains("61:recheck_feedback_failed"))
        assertTrue(header.contains("62:recheck_identity_mismatch"))
        assertTrue(header.contains("mms_hint_failure(event=18,stage=5,reason=5) count=1:enqueue,2:recovery,3:postprocess,4:capture"))
        assertTrue(header.contains("phone_read_outcomes=1:skipped_no_candidate"))
        assertTrue(header.contains("15:mms_recheck_selection_unclassified"))
        assertTrue(header.contains("9:locked gateway_progress phase=20:mms_cleanup"))
        assertTrue(header.contains("count=marked,processed=unlinked,pending=pending_unlink"))
        assertTrue(lines[1].startsWith("event=24 "))
        assertFalse(lines.any { it.isBlank() })
    }

    @Test fun exportHeaderDocumentsTheSummaryAndRollupVocabulary() = runBlocking {
        var snapshot: File? = null
        val log = DiagnosticsLog(context, { file -> snapshot = file; android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)

        assertNotNull(log.export())

        val header = requireNotNull(snapshot).readLines().first()
        assertTrue(header.startsWith("schema=3 "))
        assertTrue(header.contains(" 31:session_start("))
        assertTrue(header.contains(" 32:rollup_sample("))
        assertTrue(header.contains(" 33:rollup_count("))
        assertTrue(header.contains(" 34:link_readiness("))
        assertTrue(header.contains("67:mark_read_failed,68:version_code,69:source_commit_prefix,70:source_dirty,71:distribution,72:native_profile,73:link_included,74:wall_clock_ms,75:uptime_ms,78:window_ms,79:awake_ms,80:process_cpu_ms,81:uid_rx_bytes,82:uid_tx_bytes,89:records_accepted,90:kind,91:key,92:rpc_entered,93:trigger,94:index_outcome,95:progress stages="))
        assertTrue(header.contains(" rollup_kinds=1:enqueue_cause,2:http_route,3:gm_link_reason,4:gateway_phase,5:thread_group"))
        assertTrue(header.contains(" thread_groups=1:main,2:kotlin_default_dispatcher,3:notification_listener,4:okhttp,5:executor_pool,6:unnamed_native,7:runtime,8:binder,9:work_manager,10:other"))
        assertTrue(header.contains(" link_readiness_triggers=1:link_event,2:retry_timer,3:other"))
        assertTrue(header.contains(" index_outcomes=0:unknown,1:reused,2:adopted,3:scanned,4:failed"))
        assertTrue(header.contains("391:superseded_retry) sweep_refusal(392:runtime_unavailable"))
        assertTrue(header.contains("402:other)"))
        assertTrue(header.contains(" note=summary_records_31-33_precede_detail_records"))
    }

    @Test fun exportHeaderDocumentsTheMmsPausePassField() = runBlocking {
        var snapshot: File? = null
        val log = DiagnosticsLog(context, { file -> snapshot = file; android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)

        assertNotNull(log.export())

        val header = requireNotNull(snapshot).readLines().first()
        assertTrue(header.contains("recheck_identity_mismatch,pause)"))
        assertTrue(header.contains("62:recheck_identity_mismatch,63:pause,64:mark_read_attempted,65:mark_read_sent,66:mark_read_canceled,67:mark_read_failed,68:version_code,"))
        assertTrue(header.contains("95:progress stages="))
        assertTrue(header.contains("mms_pause=0:none,1:absolute_recovery_capacity,2:recovery_capacity,3:local_capacity,4:remote_storage"))
    }

    @Test fun fullQueueDropsRecordsWithoutBlockingTheProducer() = runBlocking {
        var dropped = 0L
        val writerEntered = CountDownLatch(1)
        val releaseWriter = CountDownLatch(1)
        val log = DiagnosticsLog(context, { file ->
            writerEntered.countDown()
            check(releaseWriter.await(30, TimeUnit.SECONDS))
            android.net.Uri.fromFile(file)
        }) { _, nextDropped, _ -> dropped = nextDropped }
        log.setEnabled(true)
        val executor = Executors.newFixedThreadPool(2)
        val exported = executor.submit<android.net.Uri?> { runBlocking { log.export() } }
        var produced: java.util.concurrent.Future<*>? = null
        var testFailure: Throwable? = null

        try {
            assertTrue(writerEntered.await(10, TimeUnit.SECONDS))
            produced = executor.submit {
                repeat(4_096) { log.record(record(1, " 30=$it")) }
            }
            produced.get(10, TimeUnit.SECONDS)
            releaseWriter.countDown()

            assertNotNull(exported.get(10, TimeUnit.SECONDS))
            assertNotNull(log.export())
            assertTrue(dropped > 0)
        } catch (failure: Throwable) {
            testFailure = failure
            throw failure
        } finally {
            log.setEnabled(false)
            releaseWriter.countDown()
            var cleanupFailure: Throwable? = null
            var executorTerminated = false
            try {
                executor.shutdown()
                executorTerminated = executor.awaitTermination(10, TimeUnit.SECONDS)
                if (!executorTerminated) {
                    executor.shutdownNow()
                    executorTerminated = executor.awaitTermination(10, TimeUnit.SECONDS)
                    assertTrue(executorTerminated)
                }
                if (executorTerminated) {
                    produced?.get()
                    exported.get()
                }
            } catch (failure: Throwable) {
                cleanupFailure = failure
            } finally {
                if (!executor.isTerminated) executor.shutdownNow()
            }
            if (executorTerminated) {
                try {
                    log.export()
                } catch (failure: Throwable) {
                    if (cleanupFailure == null) cleanupFailure = failure else cleanupFailure.addSuppressed(failure)
                }
            }
            cleanupFailure?.let { failure ->
                testFailure?.addSuppressed(failure) ?: throw failure
            }
        }
    }

    @Test fun providerFactoryFailureCleansPartialSnapshotAndReportsTypedError() = runBlocking {
        var error: DiagnosticsError? = null
        val log = DiagnosticsLog(context, { throw IllegalStateException("fixture failure") }) { _, _, nextError -> error = nextError }
        log.setEnabled(true)
        log.record(record())

        val exported = log.export()

        assertNull(exported)
        assertEquals(DiagnosticsError.EXPORT, error)
        assertTrue(shareDirectory.listFiles().orEmpty().isEmpty())
    }

    @Test fun storageAndRotationFailuresAreReportedWithoutEscapingProducer() {
        retainedDirectory.parentFile!!.mkdirs()
        retainedDirectory.writeText("not a directory")
        val storageError = CountDownLatch(1)
        val log = DiagnosticsLog(context) { _, _, error -> if (error == DiagnosticsError.STORAGE) storageError.countDown() }

        log.setEnabled(true)
        log.record(record())

        assertTrue(storageError.await(2, TimeUnit.SECONDS))
        assertTrue(retainedDirectory.isFile)
    }

    @Test fun rotationDeleteFailureIsReportedWithoutDeletingHistory() = runBlocking {
        retainedDirectory.mkdirs()
        val old = record(1, " 30=111")
        File(retainedDirectory, "current.log").writeText(("$old\n").repeat(2 * 1024 * 1024 / (old.length + 1)))
        val blockedPrevious = File(retainedDirectory, "previous.log").apply { mkdirs() }
        File(blockedPrevious, "keep").writeText("history")
        val storageError = CountDownLatch(1)
        val log = DiagnosticsLog(context, { file -> android.net.Uri.fromFile(file) }) { _, _, error ->
            if (error == DiagnosticsError.STORAGE) storageError.countDown()
        }
        log.setEnabled(true)
        log.record(record(2, " 30=222"))

        log.export()

        assertTrue(storageError.await(2, TimeUnit.SECONDS))
        assertTrue(File(blockedPrevious, "keep").exists())
    }

    @Test fun clearReportsFailedDeletesAndRemainingBytes() = runBlocking {
        shareDirectory.mkdirs()
        val undeletable = File(shareDirectory, "nested").apply { mkdirs() }
        File(undeletable, "snapshot.log").writeText("held")
        var error: DiagnosticsError? = null
        val log = DiagnosticsLog(context) { _, _, nextError -> error = nextError }

        assertEquals(false, log.clear())

        assertEquals(DiagnosticsError.CLEAR, error)
        assertTrue(undeletable.exists())
    }

    @Test fun clearFencesQueuedDataAndDeletesGrantedSnapshots() = runBlocking {
        val log = DiagnosticsLog(context, { file -> android.net.Uri.fromFile(file) }) { _, _, _ -> }
        log.setEnabled(true)
        repeat(128) { log.record(record(1, " 30=$it")) }
        assertNotNull(log.export())

        assertEquals(true, log.clear())

        assertEquals(listOf("summary-current.log"), retainedDirectory.listFiles().orEmpty().map(File::getName))
        assertEquals(1, File(retainedDirectory, "summary-current.log").readLines().size)
        assertTrue(shareDirectory.listFiles().orEmpty().isEmpty())
    }

    @Test fun actualFileProviderIntegrationExposesPlainTextSnapshotMetadata() = runBlocking {
        shareDirectory.mkdirs()
        val fixture = File(shareDirectory, "provider-fixture.log").apply { writeText("fixture") }
        val directUri = FileProvider.getUriForFile(context, "${BuildConfig.APPLICATION_ID}.mms-files", fixture)
        val log = DiagnosticsLog(context) { _, _, _ -> }
        log.setEnabled(true)
        log.record(record())

        val uri = log.export()

        assertNotNull(uri)
        assertEquals("content", directUri.scheme)
        assertEquals("content", uri!!.scheme)
        assertTrue(uri.toString().contains("mms-files"))
        assertEquals("text/plain", context.contentResolver.getType(uri))
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)!!.use { cursor ->
            assertTrue(cursor.moveToFirst())
            assertTrue(cursor.getString(0).endsWith(".txt"))
        }
    }

    private fun writeOversize(file: File, event: Int) {
        val payload = "9".repeat(430)
        file.bufferedWriter().use { output ->
            repeat(4_500) { index -> output.appendLine(record(event, " 30=$event$index 31=$payload")) }
        }
    }

    @Test fun retainedTimeRangeCoversAnchoredRecords() = runBlocking {
        val log = DiagnosticsLog(context, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        assertNull(log.retainedTimeRangeMs())
        log.setEnabled(true)
        log.record(queuedRecord)
        log.readRetainedReportLines()
        assertEquals(anchorWallClockMs to anchorWallClockMs + 2_000, log.retainedTimeRangeMs())
    }

    @Test fun retainedTimeRangeStaysUnknownForUnanchoredRecords() = runBlocking {
        val log = DiagnosticsLog(context, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        log.setEnabled(true)
        log.record("event=1 session=9 timestamp_ms=3000 trace=0")
        assertTrue(log.readRetainedReportLines().contains("event=1 session=9 timestamp_ms=3000 trace=0"))
        assertNull(log.retainedTimeRangeMs())
    }

    @Test fun retainedTimeRangeIsRestoredFromAnchoredFilesAfterRestart() = runBlocking {
        writeAnchoredFiles()
        val log = DiagnosticsLog(context, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        log.readRetainedReportLines()
        assertEquals(anchorWallClockMs to anchorWallClockMs + 2_000, log.retainedTimeRangeMs())
    }

    @Test fun clearRemovesTheRetainedTimeRange() = runBlocking {
        writeAnchoredFiles()
        val log = DiagnosticsLog(context, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        log.readRetainedReportLines()
        assertNotNull(log.retainedTimeRangeMs())
        log.clear()
        assertNull(log.retainedTimeRangeMs())
    }

    @Test fun rotationDropsTheOldestFileFromTheRetainedTimeRange() = runBlocking {
        retainedDirectory.mkdirs()
        File(retainedDirectory, "summary-current.log").writeText(anchorLine())
        File(retainedDirectory, "previous.log").writeText("event=1 session=7 timestamp_ms=600 trace=0\n")
        // Fills the current detail file to 300 bytes short of its 1792 KiB cap, so the next record rotates it.
        // Lines stay within MAX_RECORD_BYTES, or repair would drop them.
        File(retainedDirectory, "current.log").bufferedWriter().use { out ->
            repeat(3669) { out.write(sizedDetailLine(2_000L + it, 500)); out.write("\n") }
            out.write(sizedDetailLine(5_669L, 208))
            out.write("\n")
        }
        val log = DiagnosticsLog(context, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        log.readRetainedReportLines()
        assertEquals(anchorWallClockMs - 400 to anchorWallClockMs + 4_669, log.retainedTimeRangeMs())

        log.setEnabled(true)
        log.record(sizedDetailLine(1_000_000L, 400))
        log.readRetainedReportLines()

        assertEquals(anchorWallClockMs to anchorWallClockMs + 999_000, log.retainedTimeRangeMs())
    }

    @Test fun recordsQueuedBeforeConsentNeverReachTheUploadSpool() = runBlocking {
        val spool = DiagnosticsUploadSpool(spoolDirectory)
        val log = DiagnosticsLog(context, spool = spool, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        val release = CountDownLatch(1)
        assertTrue(log.submitOwnerTask { release.await() })
        log.setEnabled(true)
        log.record(queuedRecord)
        spool.setActive(true)
        release.countDown()
        assertTrue(log.readRetainedReportLines().contains(queuedRecord))
        assertFalse(spool.peekBatch().contains(queuedRecord))
    }

    @Test fun recordsAdmittedAfterConsentReachTheUploadSpool() = runBlocking {
        val spool = DiagnosticsUploadSpool(spoolDirectory)
        spool.setActive(true)
        val log = DiagnosticsLog(context, spool = spool, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        log.setEnabled(true)
        log.record(queuedRecord)
        log.readRetainedReportLines()
        assertTrue(spool.peekBatch().contains(queuedRecord))
    }

    @Test fun stopAndRegrantDiscardRecordsQueuedUnderTheEarlierGrant() = runBlocking {
        val spool = DiagnosticsUploadSpool(spoolDirectory)
        spool.setActive(true)
        val log = DiagnosticsLog(context, spool = spool, sessionStart = anchoredSessionStart()) { _, _, _ -> }
        val release = CountDownLatch(1)
        assertTrue(log.submitOwnerTask { release.await() })
        log.setEnabled(true)
        log.record(queuedRecord)
        spool.setActive(false)
        spool.setActive(true)
        release.countDown()
        assertTrue(log.readRetainedReportLines().contains(queuedRecord))
        assertFalse(spool.peekBatch().contains(queuedRecord))
    }

    private fun anchoredSessionStart() = SessionStartRecord(
        linkIncluded = { false },
        session = { 7L },
        elapsedMs = { 1_000L },
        wallClockMs = { anchorWallClockMs },
        uptimeMs = { 1_000L },
    )

    private fun anchorLine(): String = "event=31 session=7 timestamp_ms=1000 trace=0 74=$anchorWallClockMs\n"

    private fun writeAnchoredFiles() {
        retainedDirectory.mkdirs()
        File(retainedDirectory, "summary-current.log").writeText(anchorLine())
        File(retainedDirectory, "current.log").writeText("event=1 session=7 timestamp_ms=3000 trace=0\n")
    }

    /** A session 7 detail record of exactly [totalBytes] bytes, newline included. */
    private fun sizedDetailLine(elapsedMs: Long, totalBytes: Int): String {
        val prefix = "event=1 session=7 timestamp_ms=$elapsedMs trace=0 1="
        return prefix + "1".repeat(totalBytes - 1 - prefix.length)
    }

    private fun record(event: Int = 1, fields: String = ""): String = "event=$event session=1 timestamp_ms=1 trace=1$fields"
}
