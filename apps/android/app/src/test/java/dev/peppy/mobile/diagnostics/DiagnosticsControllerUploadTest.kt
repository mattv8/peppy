package dev.peppy.mobile.diagnostics

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.security.AesGcmSecretBox
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.nio.file.AtomicMoveNotSupportedException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.zip.GZIPInputStream
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.async
import kotlinx.coroutines.Dispatchers
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsControllerUploadTest {
    @get:Rule val temporaryFolder = TemporaryFolder()

    private val context = ApplicationProvider.getApplicationContext<Context>()
    private val key: SecretKey = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
    private val secretBox = AesGcmSecretBox { key }
    private var now = NOW_MS
    private var enrollment: EnrollmentContext = UNLOCKED
    private val transport = FakeTransport()
    private val scheduled = mutableListOf<Boolean>()
    private lateinit var spool: DiagnosticsUploadSpool
    private lateinit var log: DiagnosticsLog
    private lateinit var grantStore: DiagnosticsGrantStore

    @Before fun setUp() {
        spool = DiagnosticsUploadSpool(File(temporaryFolder.root, "spool"))
        grantStore = DiagnosticsGrantStore(File(temporaryFolder.root, "grant"), secretBox)
    }

    private fun initController(
        preferences: DiagnosticsPreferences = DiagnosticsPreferences(context),
        revocationStore: DiagnosticsRevocationStore =
            FileDiagnosticsRevocationStore(File(context.noBackupFilesDir, "diagnostics-revoked-streams")),
        nowMs: () -> Long = { now },
    ) {
        log = DiagnosticsLog(context, spool = spool) { _, _, _ -> }
        DiagnosticsController.initializeForTest(
            context = context,
            preferences = preferences,
            log = log,
            spool = spool,
            grantStore = grantStore,
            transport = transport,
            configuredIngestUrl = INGEST_URL,
            enrolledContextProvider = { enrollment },
            scheduler = { scheduled += it },
            nowMs = nowMs,
            revocationStore = revocationStore,
        )
    }

    /** Polls until [condition] holds, for work the controller hands to its IO-side wipe. */
    private fun awaitUntil(timeoutMs: Long = 5_000, condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs)
        while (!condition()) {
            if (System.nanoTime() > deadline) fail("condition not met within ${timeoutMs}ms")
            Thread.sleep(10)
        }
    }

    /** Enables Auto-share, then waits for the log's writer to finish the session record it writes into the spool. */
    private fun enableAutoShare(): Boolean = runBlocking {
        DiagnosticsController.setAutoShare(context, true).also { log.readRetainedReportLines() }
    }

    private fun flush() = runBlocking { DiagnosticsController.flushSpoolOnce() }

    private fun writeRetained(fileName: String, lines: List<String>) {
        val directory = File(context.noBackupFilesDir, "diagnostics").apply { mkdirs() }
        File(directory, fileName).writeText(lines.joinToString("") { "$it\n" })
    }

    @Test fun sendReportUploadsGzippedOtlpWithStateSummaryAndDetailRecords() {
        writeRetained("summary-current.log", listOf("event=31 session=7 timestamp_ms=1 trace=1 74=1700000000000"))
        writeRetained("current.log", listOf("event=10 session=7 timestamp_ms=100 trace=2 1=2"))
        initController()

        val result = runBlocking { DiagnosticsController.sendReport(DiagnosticReportCategory.SENDING) }

        assertNotNull(result)
        assertTrue(result!!.reportId.matches(Regex("PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}")))
        assertEquals(3, result.receivedEvents)
        val payload = transport.reportBodies.single()
        assertEquals(0x1f, payload[0].toInt() and 0xff)
        val json = GZIPInputStream(ByteArrayInputStream(payload)).readBytes().toString(Charsets.UTF_8)
        val logRecords = JSONObject(json).getJSONArray("resourceLogs").getJSONObject(0)
            .getJSONArray("scopeLogs").getJSONObject(0).getJSONArray("logRecords")
        assertEquals(3, logRecords.length())
        assertNull(DiagnosticsController.state.value.error)
    }

    @Test fun reportLinesAreCappedToNewestDetailRecords() {
        writeRetained("current.log", (1..MAX_DETAIL + 5).map { "event=10 session=7 timestamp_ms=$it trace=$it" })
        initController()

        val lines = runBlocking { log.readRetainedReportLines() }

        assertEquals(MAX_DETAIL + 1, lines.size)
        assertTrue(lines.first().startsWith("event=24 "))
        assertEquals("event=10 session=7 timestamp_ms=${MAX_DETAIL + 5} trace=${MAX_DETAIL + 5}", lines.last())
    }

    @Test fun reportWithoutRetainedLogsFailsWithUploadError() {
        initController()

        val result = runBlocking { DiagnosticsController.sendReport(DiagnosticReportCategory.OTHER) }

        assertNull(result)
        assertEquals(DiagnosticsError.UPLOAD, DiagnosticsController.state.value.error)
        assertTrue(transport.reportBodies.isEmpty())
        DiagnosticsController.clearUploadError()
        assertNull(DiagnosticsController.state.value.error)
    }

    @Test fun autoShareMintsGrantAndLocksVerboseLoggingOn() {
        initController()

        assertTrue(enableAutoShare())

        val state = DiagnosticsController.state.value
        assertTrue(state.enabled)
        assertTrue(state.autoShareEnabled)
        assertEquals((NOW_MS / 1000 + GRANT_SECONDS) * 1000, state.autoShareExpiresAtMs)
        val stored = grantStore.read()
        assertNotNull(stored)
        assertEquals(INGEST_URL, stored!!.ingestUrl)
        assertTrue(scheduled.last())
        DiagnosticsController.setEnabled(false)
        assertTrue(DiagnosticsController.state.value.enabled)
    }

    @Test fun wipeDuringFirstMintPreventsActivation() = runBlocking {
        initController()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        transport.onMint = { entered.countDown(); release.await(10, TimeUnit.SECONDS) }
        val result = async(Dispatchers.Default) { DiagnosticsController.setAutoShare(context, true) }
        assertTrue(entered.await(10, TimeUnit.SECONDS))
        DiagnosticsController.wipeAutoShareIfInitialized()
        release.countDown()
        assertFalse(result.await())
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertFalse(DiagnosticsController.state.value.enabled)
        assertNull(grantStore.read())
        assertFalse(scheduled.contains(true))
    }

    @Test fun mintRejectsDifferentOriginAndInvalidExpiry() {
        initController()
        for ((url, expiry) in listOf(
            "https://other.example.com" to (NOW_MS / 1000 + GRANT_SECONDS),
            "https://ingest.example.com:8443" to (NOW_MS / 1000 + GRANT_SECONDS),
            INGEST_URL to (NOW_MS / 1000 + GRANT_SECONDS + 301),
            INGEST_URL to Long.MAX_VALUE,
        )) {
            transport.mintUrl = url
            transport.mintExpiry = expiry
            assertFalse(enableAutoShare())
            assertNull(grantStore.read())
        }
    }

    @Test fun restoreRejectsWrongOriginAndExcessiveExpiry() {
        for ((url, expiry) in listOf(
            "https://other.example.com" to (NOW_MS + GRANT_SECONDS * 1000),
            "https://ingest.example.com:8443" to (NOW_MS + GRANT_SECONDS * 1000),
            INGEST_URL to (NOW_MS + (GRANT_SECONDS + 301) * 1000),
            INGEST_URL to Long.MAX_VALUE,
        )) {
            DiagnosticsPreferences(context).commitAutoShareState(true, "c23ec519-7e31-4be1-9149-1c04e195de06")
            grantStore.write(DiagnosticsStoredGrant("grant-token", expiry, "c23ec519-7e31-4be1-9149-1c04e195de06", url))
            initController()
            assertFalse(DiagnosticsController.state.value.autoShareEnabled)
            assertNull(grantStore.read())
        }
    }

    @Test fun disabledPreferencePreventsGrantRestoration() {
        initController()
        assertTrue(enableAutoShare())
        DiagnosticsPreferences(context).setEnabled(false)
        initController()
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertNull(grantStore.read())
    }

    @Test fun failedGrantDeletionDisablesUploadsAndCannotRestore() {
        var failDeletion = false
        val directory = object : File(temporaryFolder.root, "blocked-grant") {
            override fun listFiles(): Array<File>? = if (failDeletion) null else super.listFiles()
            override fun delete(): Boolean = if (failDeletion) false else super.delete()
        }
        grantStore = DiagnosticsGrantStore(directory, secretBox)
        initController()
        assertTrue(enableAutoShare())
        spool.append(RECORD)
        failDeletion = true
        assertFalse(runBlocking { DiagnosticsController.setAutoShare(context, false) })
        assertEquals(DiagnosticsError.AUTO_SHARE, DiagnosticsController.state.value.error)
        DiagnosticsController.clearUploadError()
        assertEquals(DiagnosticsError.AUTO_SHARE, DiagnosticsController.state.value.error)
        assertNotNull(grantStore.read())
        flush()
        assertEquals(0, transport.continuousCalls)
        failDeletion = false
        DiagnosticsController.setEnabled(true)
        initController()
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertNull(grantStore.read())
    }

    @Test fun autoShareRefusedWhileLocked() {
        enrollment = LOCKED
        initController()

        assertFalse(enableAutoShare())

        assertEquals(DiagnosticsError.AUTO_SHARE, DiagnosticsController.state.value.error)
        assertFalse(DiagnosticsController.state.value.enabled)
        assertEquals(0, transport.mintCalls)
        assertNull(grantStore.read())
    }

    @Test fun autoShareOffWorksWhileLockedAndKeepsRetainedLogs() {
        writeRetained("current.log", listOf("event=10 session=7 timestamp_ms=100 trace=2 1=2"))
        initController()
        enableAutoShare()
        enrollment = LOCKED

        assertTrue(runBlocking { DiagnosticsController.setAutoShare(context, false) })

        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertFalse(DiagnosticsController.state.value.enabled)
        assertNull(grantStore.read())
        assertTrue(File(context.noBackupFilesDir, "diagnostics/current.log").isFile)
    }

    @Test fun unauthorizedContinuousUploadWipesGrantSpoolAndVerbose() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        transport.continuousStatuses += 401

        flush()

        assertNull(grantStore.read())
        assertTrue(spool.peekBatch().isEmpty())
        assertFalse(DiagnosticsController.state.value.enabled)
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun forbiddenContinuousUploadWipesAutoShare() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        transport.continuousStatuses += 403

        flush()

        assertNull(grantStore.read())
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun expiredGrantIsWipedOnFlush() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        now += EXPIRY_JUMP_MS

        flush()

        assertEquals(0, transport.continuousCalls)
        assertNull(grantStore.read())
        assertTrue(spool.peekBatch().isEmpty())
        assertFalse(DiagnosticsController.state.value.enabled)
    }

    @Test fun expiredGrantIsWipedOnStartup() {
        initController()
        enableAutoShare()
        now += EXPIRY_JUMP_MS

        initController()

        assertNull(grantStore.read())
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertFalse(DiagnosticsController.state.value.enabled)
    }

    @Test fun validGrantIsRestoredOnStartupWithVerboseLockedOn() {
        initController()
        enableAutoShare()

        initController()

        assertTrue(DiagnosticsController.state.value.enabled)
        assertTrue(DiagnosticsController.state.value.autoShareEnabled)
        assertTrue(scheduled.last())
    }

    @Test fun clearWipesAutoShareGrantSpoolAndVerbose() {
        initController()
        enableAutoShare()
        spool.append(RECORD)

        runBlocking { DiagnosticsController.clear() }

        assertNull(grantStore.read())
        assertTrue(spool.peekBatch().isEmpty())
        assertFalse(DiagnosticsController.state.value.enabled)
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun wipeAutoShareIfInitializedWipesGrantSpoolAndVerbose() {
        initController()
        enableAutoShare()
        spool.append(RECORD)

        DiagnosticsController.wipeAutoShareIfInitialized()

        assertNull(grantStore.read())
        assertTrue(spool.peekBatch().isEmpty())
        assertFalse(DiagnosticsController.state.value.enabled)
    }

    @Test fun clientErrorDropsBatchWithoutRetry() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        spool.append(RECORD)
        transport.continuousStatuses += 400

        flush()

        assertEquals(1, transport.continuousCalls)
        assertTrue(spool.peekBatch().isEmpty())
        assertNotNull(grantStore.read())
    }

    @Test fun serverErrorBacksOffExponentiallyWithoutImmediateRetry() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        transport.continuousStatuses += listOf(503, 503, 503)

        flush()
        assertEquals(1, transport.continuousCalls)
        flush()
        assertEquals(1, transport.continuousCalls)

        now += MINUTE_MS
        flush()
        assertEquals(2, transport.continuousCalls)
        now += 2 * MINUTE_MS - 1
        flush()
        assertEquals(2, transport.continuousCalls)
        now += 1
        flush()
        assertEquals(3, transport.continuousCalls)
        assertNotNull(grantStore.read())
    }

    @Test fun offlineContinuousUploadKeepsBatchForNextWindow() {
        initController()
        enableAutoShare()
        spool.append(RECORD)
        transport.continuousStatuses += OFFLINE

        flush()

        assertEquals(1, transport.continuousCalls)
        assertTrue(spool.peekBatch().contains(RECORD))
        assertNotNull(grantStore.read())
    }

    @Test fun newGrantClearsPreviousSpool() {
        initController()
        spool.setActive(true)
        spool.append(RECORD)
        assertTrue(enableAutoShare())
        assertFalse(spool.peekBatch().contains(RECORD))
    }

    @Test fun failedGrantAndPreferenceCleanupRevokesStream() {
        var failDeletion = false
        val directory = object : File(temporaryFolder.root, "blocked-grant") {
            override fun listFiles(): Array<File>? = if (failDeletion) null else super.listFiles()
            override fun delete(): Boolean = if (failDeletion) false else super.delete()
        }
        grantStore = DiagnosticsGrantStore(directory, secretBox)
        val preferences = object : DiagnosticsPreferences(context) {
            override fun commitAutoShareState(enabled: Boolean, streamId: String?): Boolean =
                if (!enabled && failDeletion) false else super.commitAutoShareState(enabled, streamId)
        }
        initController(preferences)
        assertTrue(enableAutoShare())
        val streamId = grantStore.read()!!.streamId
        failDeletion = true
        assertFalse(runBlocking { DiagnosticsController.setAutoShare(context, false) })
        assertTrue(FileDiagnosticsRevocationStore(File(context.noBackupFilesDir, "diagnostics-revoked-streams")).isRevoked(streamId))
        initController(preferences)
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun wipeBeforeTransportSendCancelsWithoutAcknowledgingOrBackoff() = runBlocking {
        initController()
        assertTrue(enableAutoShare())
        spool.append(RECORD)
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        transport.beforeContinuous = { entered.countDown(); release.await(10, TimeUnit.SECONDS) }
        val upload = async(Dispatchers.Default) { DiagnosticsController.flushSpoolOnce() }
        assertTrue(entered.await(10, TimeUnit.SECONDS))
        DiagnosticsController.wipeAutoShareIfInitialized()
        release.countDown()
        upload.await()
        assertEquals(0, transport.continuousCalls)
        assertTrue(transport.cancellations > 0)
        transport.beforeContinuous = {}
        assertTrue(enableAutoShare())
        spool.append(RECORD)
        DiagnosticsController.flushSpoolOnce()
        assertEquals(1, transport.continuousCalls)
    }

    @Test fun offlineExpiryDisablesRecordingAndAcceptsSameOriginPath() {
        transport.mintUrl = "$INGEST_URL/prefix"
        initController()
        assertTrue(enableAutoShare())
        assertEquals("$INGEST_URL/prefix", grantStore.read()!!.ingestUrl)
        initController()
        assertTrue(DiagnosticsController.state.value.autoShareEnabled)
        now += EXPIRY_JUMP_MS
        DiagnosticsController.refreshEnrollmentContext("https://peppy.pro")
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertFalse(DiagnosticsController.state.value.enabled)
        // The durable spool wipe runs off the caller's thread; once it lands, a record offered after expiry is refused.
        awaitUntil { spool.peekBatch().isEmpty() }
        spool.append(RECORD)
        assertTrue(spool.peekBatch().isEmpty())
    }

    @Test fun unreadableRevocationStoreFailsClosedAndMissingOneIsEmpty() {
        val unreadable = FileDiagnosticsRevocationStore(temporaryFolder.newFolder("revocations-as-directory"))
        assertTrue(unreadable.isRevoked(STREAM_ID))
        assertFalse(unreadable.markRevoked(STREAM_ID))

        val missing = FileDiagnosticsRevocationStore(File(temporaryFolder.root, "absent-revocations"))
        assertFalse(missing.isRevoked(STREAM_ID))
    }

    @Test fun revocationStoreRoundTripsStreamIdsDurably() {
        val store = FileDiagnosticsRevocationStore(File(temporaryFolder.root, "revoked-streams"))

        assertTrue(store.markRevoked(STREAM_ID))

        assertTrue(store.isRevoked(STREAM_ID))
        assertFalse(store.isRevoked("other-stream"))
    }

    @Test fun failedRevocationDuringDoubleFailureWipeReportsStorageError() {
        var failDeletion = false
        val directory = object : File(temporaryFolder.root, "blocked-grant") {
            override fun listFiles(): Array<File>? = if (failDeletion) null else super.listFiles()
            override fun delete(): Boolean = if (failDeletion) false else super.delete()
        }
        grantStore = DiagnosticsGrantStore(directory, secretBox)
        val preferences = object : DiagnosticsPreferences(context) {
            override fun commitAutoShareState(enabled: Boolean, streamId: String?): Boolean =
                if (!enabled && failDeletion) false else super.commitAutoShareState(enabled, streamId)
        }
        val unwritableRevocations = FileDiagnosticsRevocationStore(temporaryFolder.newFolder("unwritable-revocations"))
        initController(preferences, revocationStore = unwritableRevocations)
        assertTrue(enableAutoShare())
        failDeletion = true

        assertFalse(runBlocking { DiagnosticsController.setAutoShare(context, false) })

        assertEquals(DiagnosticsError.STORAGE, DiagnosticsController.state.value.error)
    }

    @Test fun expiryWatchdogFencesAutoShareWhenClockPassesDeadlineWithoutFlushOrRefresh() {
        val clock = AtomicLong(NOW_MS)
        transport.mintExpiry = (NOW_MS + WATCHDOG_LIFETIME_MS) / 1000
        initController(nowMs = clock::get)
        assertTrue(enableAutoShare())

        // The watchdog is parked on its delay before the clock moves, so it must rearm rather than expire early.
        Thread.sleep(200)
        assertTrue(DiagnosticsController.state.value.autoShareEnabled)

        clock.set(NOW_MS + WATCHDOG_LIFETIME_MS)
        awaitUntil { !DiagnosticsController.state.value.autoShareEnabled }
        assertFalse(DiagnosticsController.state.value.enabled)
        awaitUntil { grantStore.read() == null }
    }

    @Test fun deadlineCrossedBeforeSendBlocksUploadAndExpiresAutoShare() {
        initController()
        assertTrue(enableAutoShare())
        spool.append(RECORD)
        transport.beforeContinuous = { now += EXPIRY_JUMP_MS }

        flush()

        assertEquals(0, transport.continuousCalls)
        assertTrue(transport.cancellations > 0)
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        awaitUntil { grantStore.read() == null }
    }

    @Test fun cancelContinuousUploadsAbortsInFlightOkHttpCallPromptly() {
        val okHttp = OkHttpDiagnosticsTransport()
        val executor = Executors.newSingleThreadExecutor()
        try {
            ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
                server.soTimeout = 10_000
                val upload = executor.submit<Int> {
                    okHttp.uploadContinuous("https://127.0.0.1:${server.localPort}", "grant-token", RECORD.toByteArray()) { true }
                }
                // Accepting proves the call is registered and in flight; the server never answers the TLS handshake.
                server.accept().use {
                    okHttp.cancelContinuousUploads()
                    val cause = try {
                        upload.get(5, TimeUnit.SECONDS)
                        null
                    } catch (error: ExecutionException) {
                        error.cause
                    }
                    assertTrue("expected a cancelled upload, got $cause", cause is IOException)
                }
            }
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun malformedOrUnterminatedRevocationSentinelFailsClosed() {
        val file = File(temporaryFolder.root, "malformed-revocations")
        val store = FileDiagnosticsRevocationStore(file)

        file.writeText("stream-a")
        assertTrue(store.isRevoked("stream-b"))

        file.writeBytes(byteArrayOf(0xC3.toByte(), 0x28))
        assertTrue(store.isRevoked("stream-b"))

        file.writeText("bad id\n")
        assertTrue(store.isRevoked("stream-b"))

        file.writeText("stream-a\n\n")
        assertTrue(store.isRevoked("stream-b"))

        file.writeText("stream-a\n")
        assertTrue(store.isRevoked("stream-a"))
        assertFalse(store.isRevoked("stream-b"))
    }

    @Test fun markRevokedMergesAtomicallyAndKeepsEveryStreamId() {
        val file = File(temporaryFolder.root, "merged-revocations")
        val store = FileDiagnosticsRevocationStore(file)

        assertTrue(store.markRevoked("stream-a"))
        assertTrue(store.markRevoked("stream-b"))

        assertEquals("stream-a\nstream-b\n", file.readText())
        assertFalse(File(temporaryFolder.root, "merged-revocations.tmp").exists())
        assertTrue(store.isRevoked("stream-a"))
        assertTrue(store.isRevoked("stream-b"))
    }

    @Test fun markRevokedRefusesToRewriteMalformedSentinel() {
        val file = File(temporaryFolder.root, "unterminated-revocations")
        file.writeText("stream-a")
        val store = FileDiagnosticsRevocationStore(file)

        assertFalse(store.markRevoked("stream-b"))

        assertEquals("stream-a", file.readText())
    }

    @Test fun continuousBatchesAcknowledgeEachBatchAndFlushRemainderNext() {
        initController()
        enableAutoShare()
        // Enabling Auto-share writes a session record ahead of anything appended afterwards.
        val preexisting = spool.peekBatch()
        val records = (1..DiagnosticsUploadSpool.MAX_BATCH_LINES + 500).map { "event=30 session=7 timestamp_ms=$it trace=$it" }
        spool.appendBatch(records)
        val queued = preexisting + records

        flush()

        // peekBatch caps one batch at MAX_BATCH_LINES, so the first upload sends exactly that prefix.
        val first = transport.continuousBodies.single()
        assertEquals(DiagnosticsUploadSpool.MAX_BATCH_LINES, logRecordCount(first))
        assertTrue(gunzipped(first).toByteArray().size < MAX_REPORT_BODY_BYTES)
        assertEquals(queued.drop(DiagnosticsUploadSpool.MAX_BATCH_LINES), spool.peekBatch())

        flush()

        assertEquals(2, transport.continuousBodies.size)
        assertEquals(queued.size - DiagnosticsUploadSpool.MAX_BATCH_LINES, logRecordCount(transport.continuousBodies[1]))
        assertTrue(spool.peekBatch().isEmpty())
    }

    @Test fun oversizedContinuousBatchTrimsToConsumedPrefix() {
        val lines = (1..19_000).map { "event=30 session=7 timestamp_ms=$it trace=$it" }

        val payload = serializeBoundedGzipped(
            records = lines,
            appVersion = "1.0",
            sourceCommit = null,
            nativeProfile = null,
            environment = "production",
            kind = DiagnosticsOtlpKind.Continuous(STREAM_ID),
            nowEpochNanos = NOW_MS * 1_000_000L,
        )

        assertTrue(payload.consumedLines in 1 until lines.size)
        assertTrue(gunzipped(payload.gzipBytes).toByteArray().size < MAX_REPORT_BODY_BYTES)
        assertEquals(payload.consumedLines, logRecordCount(payload.gzipBytes))
    }

    private fun gunzipped(gzipped: ByteArray): String =
        GZIPInputStream(ByteArrayInputStream(gzipped)).readBytes().toString(Charsets.UTF_8)

    private fun logRecordCount(gzipped: ByteArray): Int =
        JSONObject(gunzipped(gzipped)).getJSONArray("resourceLogs").getJSONObject(0)
            .getJSONArray("scopeLogs").getJSONObject(0).getJSONArray("logRecords").length()

    @Test fun backwardClockShiftBeforeExpiryRearmsWatchdogUntilDeadlinePasses() {
        val clock = AtomicLong(NOW_MS)
        // Readings handed out before the shared clock: the watchdog's wake read, then a backward read at the expiry check.
        val readings = ConcurrentLinkedQueue<Long>()
        transport.mintExpiry = (NOW_MS + WATCHDOG_LIFETIME_MS) / 1000
        initController(nowMs = { readings.poll() ?: clock.get() })
        assertTrue(enableAutoShare())

        // Lets the watchdog park on its delay before the scripted readings start.
        Thread.sleep(200)
        readings += NOW_MS + WATCHDOG_LIFETIME_MS
        readings += NOW_MS + WATCHDOG_LIFETIME_MS / 2
        awaitUntil { readings.isEmpty() }
        assertTrue(DiagnosticsController.state.value.autoShareEnabled)

        clock.set(NOW_MS + WATCHDOG_LIFETIME_MS)
        awaitUntil { !DiagnosticsController.state.value.autoShareEnabled }
        assertFalse(DiagnosticsController.state.value.enabled)
    }

    @Test fun verboseTurnedOnAfterExpiryIsKeptWhileGrantIsWiped() {
        val clock = AtomicLong(NOW_MS)
        val preferences = DiagnosticsPreferences(context)
        initController(preferences, nowMs = clock::get)
        assertTrue(enableAutoShare())
        clock.set(NOW_MS + GRANT_SECONDS * 1000)
        assertTrue(DiagnosticsController.enforceExpiryIfDue())

        DiagnosticsController.setEnabled(true)

        awaitUntil { grantStore.read() == null && preferences.autoShareStreamId() == null }
        assertTrue(DiagnosticsController.state.value.enabled)
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertTrue(preferences.enabled())
    }

    /** Blocks the first [exists] call after [armed] is set. grantStore.clear() makes that call while holding epochMonitor. */
    private inner class BlockingGrantDirectory(root: File) : File(root, "blocking-grant") {
        val armed = AtomicBoolean(false)
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)

        override fun exists(): Boolean {
            if (armed.compareAndSet(true, false)) {
                entered.countDown()
                release.await(10, TimeUnit.SECONDS)
            }
            return super.exists()
        }
    }

    /** Blocks the first Auto-share-off commit (no stream id) after [armed] is set, and records the Verbose value it wrote. */
    private inner class GatedPreferences(ctx: Context) : DiagnosticsPreferences(ctx) {
        val armed = AtomicBoolean(false)
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        @Volatile var gatedEnabled: Boolean? = null

        override fun commitAutoShareState(enabled: Boolean, streamId: String?): Boolean {
            if (streamId == null && armed.compareAndSet(true, false)) {
                gatedEnabled = enabled
                entered.countDown()
                release.await(10, TimeUnit.SECONDS)
            }
            return super.commitAutoShareState(enabled, streamId)
        }
    }

    /** The controller's private lock, so a test can hold it across an expiry and a toggle. */
    private fun epochMonitor(): Any =
        DiagnosticsController::class.java.getDeclaredField("epochMonitor").apply { isAccessible = true }.get(null)

    /** Fails unless [thread] is waiting on a monitor, which is what a serialized toggle does during the wipe. */
    private fun awaitBlocked(thread: Thread) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
        while (thread.state != Thread.State.BLOCKED) {
            if (System.nanoTime() > deadline) fail("expected ${thread.name} to block on epochMonitor, was ${thread.state}")
            Thread.sleep(5)
        }
    }

    @Test fun atomicMoveUnsupportedFailsClosedAndSurfacesStorageError() {
        val file = File(temporaryFolder.root, "unsupported-move-revocations")
        val unsupported = FileDiagnosticsRevocationStore(file) { _, _ ->
            throw AtomicMoveNotSupportedException(file.path, file.path, "no atomic move")
        }

        assertFalse(unsupported.markRevoked(STREAM_ID))

        assertFalse(File(temporaryFolder.root, "unsupported-move-revocations.tmp").exists())
        assertFalse(file.exists())

        // Auto-share off with the grant and preference both failing: the revocation cannot be made durable, so STORAGE.
        var failDeletion = false
        val directory = object : File(temporaryFolder.root, "blocked-grant") {
            override fun listFiles(): Array<File>? = if (failDeletion) null else super.listFiles()
            override fun delete(): Boolean = if (failDeletion) false else super.delete()
        }
        grantStore = DiagnosticsGrantStore(directory, secretBox)
        val preferences = object : DiagnosticsPreferences(context) {
            override fun commitAutoShareState(enabled: Boolean, streamId: String?): Boolean =
                if (!enabled && failDeletion) false else super.commitAutoShareState(enabled, streamId)
        }
        val failingRevocations = FileDiagnosticsRevocationStore(File(temporaryFolder.root, "off-revocations")) { _, _ ->
            throw AtomicMoveNotSupportedException("source", "target", "no atomic move")
        }
        initController(preferences, revocationStore = failingRevocations)
        assertTrue(enableAutoShare())
        failDeletion = true

        assertFalse(runBlocking { DiagnosticsController.setAutoShare(context, false) })

        assertEquals(DiagnosticsError.STORAGE, DiagnosticsController.state.value.error)
    }

    @Test fun toggleDuringExpiryWipeWaitsAndLaterToggleWins() {
        val clock = AtomicLong(NOW_MS)
        val directory = BlockingGrantDirectory(temporaryFolder.root)
        grantStore = DiagnosticsGrantStore(directory, secretBox)
        val preferences = DiagnosticsPreferences(context)
        initController(preferences, nowMs = clock::get)
        assertTrue(enableAutoShare())
        clock.set(NOW_MS + GRANT_SECONDS * 1000)
        directory.armed.set(true)

        assertTrue(DiagnosticsController.enforceExpiryIfDue())
        assertTrue(directory.entered.await(5, TimeUnit.SECONDS))
        // The wipe is inside grantStore.clear() holding epochMonitor, so the toggle must wait for it.
        val toggle = Thread { DiagnosticsController.setEnabled(true) }.apply { start() }
        awaitBlocked(toggle)
        directory.release.countDown()
        toggle.join(5_000)

        assertFalse(toggle.isAlive)
        assertTrue(DiagnosticsController.state.value.enabled)
        assertTrue(preferences.enabled())
        assertNull(preferences.autoShareStreamId())
        assertNull(grantStore.read())
    }

    @Test fun disablingVerboseDuringExpiryWipeIsNotOverwrittenByKeptLocalVerbose() {
        val clock = AtomicLong(NOW_MS)
        val preferences = GatedPreferences(context)
        initController(preferences, nowMs = clock::get)
        assertTrue(enableAutoShare())
        clock.set(NOW_MS + GRANT_SECONDS * 1000)
        preferences.armed.set(true)

        // Holding the monitor lets the fence and the user's Verbose-on both land before the wipe samples its state.
        synchronized(epochMonitor()) {
            assertTrue(DiagnosticsController.enforceExpiryIfDue())
            DiagnosticsController.setEnabled(true)
        }
        assertTrue(preferences.entered.await(5, TimeUnit.SECONDS))
        // The wipe sampled Verbose as on and is parked at its commit; a disable issued now must wait for the wipe.
        assertEquals(true, preferences.gatedEnabled)
        val toggle = Thread { DiagnosticsController.setEnabled(false) }.apply { start() }
        awaitBlocked(toggle)
        preferences.release.countDown()
        toggle.join(5_000)

        assertFalse(toggle.isAlive)
        assertFalse(DiagnosticsController.state.value.enabled)
        assertFalse(preferences.enabled())
        assertNull(preferences.autoShareStreamId())
    }

    private companion object {
        const val NOW_MS = 1_900_000_000_000L
        const val STREAM_ID = "c23ec519-7e31-4be1-9149-1c04e195de06"
        const val WATCHDOG_LIFETIME_MS = 1_000L
        const val INGEST_URL = "https://ingest.example.com"
        const val GRANT_SECONDS = 604_800L
        const val MINUTE_MS = 60_000L
        const val EXPIRY_JUMP_MS = 8 * 24 * 60 * MINUTE_MS
        const val MAX_DETAIL = 3000
        const val OFFLINE = -1
        const val RECORD = "event=10 session=7 timestamp_ms=100 trace=2 1=2"
        val UNLOCKED: EnrollmentContext = Triple(true, true, "https://peppy.pro" to "device-bearer")
        val LOCKED: EnrollmentContext = Triple(true, false, "https://peppy.pro" to "device-bearer")
    }

    private inner class FakeTransport : DiagnosticsTransport {
        val reportBodies = mutableListOf<ByteArray>()
        var mintCalls = 0
        var continuousCalls = 0
        val continuousBodies = mutableListOf<ByteArray>()
        var onMint: () -> Unit = {}
        var beforeContinuous: () -> Unit = {}
        var cancellations = 0
        var mintUrl = INGEST_URL
        var mintExpiry: Long? = null
        /** Statuses for successive continuous uploads; [OFFLINE] raises an IOException. */
        val continuousStatuses = ArrayDeque<Int>()

        override fun uploadReport(ingestBaseUrl: String, gzippedPayload: ByteArray): Int {
            reportBodies += gzippedPayload
            return 200
        }

        override fun mintGrant(deviceBearer: String, hostedOrigin: String): DiagnosticsGrantWireResponse? {
            mintCalls += 1
            onMint()
            return DiagnosticsGrantWireResponse(
                grantToken = "grant-token",
                expiresAtEpochSeconds = mintExpiry ?: (now / 1000 + GRANT_SECONDS),
                dailyBytes = 1024,
                ingestUrl = mintUrl,
            )
        }

        override fun uploadContinuous(
            ingestBaseUrl: String, grantToken: String, gzippedPayload: ByteArray, canProceed: () -> Boolean,
        ): Int {
            beforeContinuous()
            if (!canProceed()) throw java.util.concurrent.CancellationException()
            continuousCalls += 1
            continuousBodies += gzippedPayload
            val status = continuousStatuses.removeFirstOrNull() ?: 200
            if (status == OFFLINE) throw IOException("offline")
            return status
        }

        override fun cancelContinuousUploads() { cancellations++ }
    }
}
