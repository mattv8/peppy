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
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicBoolean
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

    @Test fun legacyDisabledGrantIsRejectedButLocalRecordingContinues() = runBlocking {
        initController()
        assertTrue(enableAutoShare())
        context.getSharedPreferences("diagnostics", Context.MODE_PRIVATE).edit().putBoolean("enabled", false).commit()
        initController()
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
    }

    @Test fun stoppingSharingAndClearingStillAllowLocalRecording() = runBlocking {
        initController()
        assertTrue(enableAutoShare())
        assertTrue(DiagnosticsController.setAutoShare(context, false))
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
        DiagnosticsController.clear()
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
    }

    @Test fun deviceRemovalWipesRetainedRecordsAndGrantButRecordingResumes() = runBlocking {
        initController()
        assertTrue(enableAutoShare())
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
        DiagnosticsController.wipeOnDeviceRemoval()
        awaitUntil { !DiagnosticsPreferences(context).removalPending() }
        assertNull(grantStore.read())
        assertFalse(log.readRetainedReportLines().contains(RECORD))
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
    }

    @Test fun expiryStopsSharingWithoutStoppingRecording() = runBlocking {
        initController()
        assertTrue(enableAutoShare())
        now += EXPIRY_JUMP_MS
        assertTrue(DiagnosticsController.enforceExpiryIfDue())
        log.record(RECORD)
        assertTrue(log.readRetainedReportLines().contains(RECORD))
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun sendReportUploadsGzippedOtlpWithStateSummaryAndDetailRecords() {
        writeRetained("summary-current.log", listOf("event=31 session=7 timestamp_ms=1 trace=1 74=1700000000000"))
        writeRetained("current.log", listOf("event=10 session=7 timestamp_ms=100 trace=2 1=2"))
        initController()

        val result = runBlocking { DiagnosticsController.sendReport(DiagnosticReportCategory.SENDING) }

        assertNotNull(result)
        assertTrue(result!!.reportId.matches(Regex("PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}")))
        assertEquals(4, result.receivedEvents)
        val payload = transport.reportBodies.single()
        assertEquals(0x1f, payload[0].toInt() and 0xff)
        val json = GZIPInputStream(ByteArrayInputStream(payload)).readBytes().toString(Charsets.UTF_8)
        val logRecords = JSONObject(json).getJSONArray("resourceLogs").getJSONObject(0)
            .getJSONArray("scopeLogs").getJSONObject(0).getJSONArray("logRecords")
        val eventCodes = (0 until logRecords.length()).map { index ->
            val attributes = logRecords.getJSONObject(index).getJSONArray("attributes")
            (0 until attributes.length()).asSequence().map { attributes.getJSONObject(it) }
                .single { it.getString("key") == "peppy.event_code" }
                .getJSONObject("value").getInt("intValue")
        }
        assertEquals(listOf(24, 31, 31, 10), eventCodes)
        assertNull(DiagnosticsController.state.value.error)
    }

    @Test fun reportLinesAreCappedToNewestDetailRecords() {
        val detail = (1..MAX_DETAIL + 5).map { "event=10 session=7 timestamp_ms=$it trace=$it" }
        writeRetained("current.log", detail)
        initController()

        val lines = runBlocking { log.readRetainedReportLines() }

        assertEquals(MAX_DETAIL + 2, lines.size)
        assertTrue(lines.first().startsWith("event=24 "))
        assertTrue(lines[1].startsWith("event=31 "))
        assertEquals(detail.takeLast(MAX_DETAIL), lines.drop(2))
    }

    @Test fun reportWithoutRetainedLogsFailsWithUploadError() {
        // Prevent the startup anchor from being persisted without disabling recording.
        File(context.noBackupFilesDir, "diagnostics").writeText("")
        initController()

        assertTrue(runBlocking { log.readRetainedReportLines().isEmpty() })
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
        assertTrue(state.autoShareEnabled)
        assertEquals((NOW_MS / 1000 + GRANT_SECONDS) * 1000, state.autoShareExpiresAtMs)
        val stored = grantStore.read()
        assertNotNull(stored)
        assertEquals(INGEST_URL, stored!!.ingestUrl)
        assertTrue(scheduled.last())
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
        assertNull(grantStore.read())
        assertFalse(scheduled.contains(true))
    }

    @Test fun removalDoesNotWaitForMintAndFencesGrant() = runBlocking {
        initController()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        transport.onMint = { entered.countDown(); release.await(10, TimeUnit.SECONDS) }
        val mint = async(Dispatchers.Default) { DiagnosticsController.setAutoShare(context, true) }
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        val removed = CountDownLatch(1)
        val thread = Thread { DiagnosticsController.wipeOnDeviceRemoval(); removed.countDown() }.apply { start() }
        try {
            assertTrue(removed.await(2, TimeUnit.SECONDS))
        } finally {
            release.countDown()
            thread.join()
        }
        assertFalse(mint.await())
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun removalBeforeReportSendBlocksUpload() = runBlocking {
        writeRetained("current.log", listOf(RECORD))
        initController()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        transport.beforeReport = { entered.countDown(); release.await(5, TimeUnit.SECONDS) }
        val report = async(Dispatchers.Default) { DiagnosticsController.sendReport(DiagnosticReportCategory.OTHER) }
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        DiagnosticsController.wipeOnDeviceRemoval()
        release.countDown()
        assertNull(report.await())
        assertTrue(transport.reportBodies.isEmpty())
    }

    @Test fun removalDuringReportSuppressesSuccessfulResult() = runBlocking {
        writeRetained("current.log", listOf(RECORD))
        initController()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        transport.afterReport = { entered.countDown(); release.await(5, TimeUnit.SECONDS) }
        val report = async(Dispatchers.Default) { DiagnosticsController.sendReport(DiagnosticReportCategory.OTHER) }
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        DiagnosticsController.wipeOnDeviceRemoval()
        release.countDown()
        assertNull(report.await())
    }

    @Test fun removalDeletesGrantBeforeReturning() {
        initController()
        assertTrue(enableAutoShare())
        DiagnosticsController.wipeOnDeviceRemoval()
        assertNull(grantStore.read())
    }

    @Test fun pendingRemovalBlocksExportAndReportUntilCleanupIsDurable() = runBlocking {
        val allowFenceRemoval = AtomicBoolean(false)
        val preferences = object : DiagnosticsPreferences(context) {
            override fun setRemovalPending(pending: Boolean): Boolean =
                if (!pending && !allowFenceRemoval.get()) false else super.setRemovalPending(pending)
        }
        assertTrue(preferences.setRemovalPending(true))
        initController(preferences)
        awaitUntil { DiagnosticsController.state.value.error == DiagnosticsError.CLEAR }
        assertNull(DiagnosticsController.export())
        assertNull(DiagnosticsController.sendReport(DiagnosticReportCategory.OTHER))
        assertTrue(preferences.removalPending())
        initController(preferences)
        assertNull(DiagnosticsController.export())
        allowFenceRemoval.set(true)
        DiagnosticsController.clear()
        assertFalse(preferences.removalPending())
    }

    @Test fun failedDeletionKeepsRemovalFenceAcrossRestart() = runBlocking {
        val preferences = DiagnosticsPreferences(context)
        preferences.setRemovalPending(false)
        initController(preferences)
        val obstruction = File(context.noBackupFilesDir, "diagnostics/undeletable").apply { mkdirs() }
        File(obstruction, "child").writeText("blocked")
        DiagnosticsController.wipeOnDeviceRemoval()
        DiagnosticsController.clear()
        assertTrue(preferences.removalPending())
        assertNull(DiagnosticsController.export())
        initController(preferences)
        assertNull(DiagnosticsController.sendReport(DiagnosticReportCategory.OTHER))
        obstruction.deleteRecursively()
        DiagnosticsController.clear()
        assertFalse(preferences.removalPending())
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
            DiagnosticsPreferences(context).commitAutoShareState("c23ec519-7e31-4be1-9149-1c04e195de06")
            grantStore.write(DiagnosticsStoredGrant("grant-token", expiry, "c23ec519-7e31-4be1-9149-1c04e195de06", url))
            initController()
            assertFalse(DiagnosticsController.state.value.autoShareEnabled)
            assertNull(grantStore.read())
        }
    }

    @Test fun disabledPreferencePreventsGrantRestoration() {
        initController()
        assertTrue(enableAutoShare())
        context.getSharedPreferences("diagnostics", Context.MODE_PRIVATE).edit().putBoolean("enabled", false).commit()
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
        initController()
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
        assertNull(grantStore.read())
    }

    @Test fun autoShareRefusedWhileLocked() {
        enrollment = LOCKED
        initController()

        assertFalse(enableAutoShare())

        assertEquals(DiagnosticsError.AUTO_SHARE, DiagnosticsController.state.value.error)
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
    }

    @Test fun expiredGrantIsWipedOnStartup() {
        initController()
        enableAutoShare()
        now += EXPIRY_JUMP_MS

        initController()

        assertNull(grantStore.read())
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun validGrantIsRestoredOnStartupWithVerboseLockedOn() {
        initController()
        enableAutoShare()

        initController()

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
        assertFalse(DiagnosticsController.state.value.autoShareEnabled)
    }

    @Test fun wipeAutoShareIfInitializedWipesGrantSpoolAndVerbose() {
        initController()
        enableAutoShare()
        spool.append(RECORD)

        DiagnosticsController.wipeAutoShareIfInitialized()

        assertNull(grantStore.read())
        assertTrue(spool.peekBatch().isEmpty())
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
            override fun commitAutoShareState(streamId: String?): Boolean =
                if (streamId == null && failDeletion) false else super.commitAutoShareState(streamId)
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
            override fun commitAutoShareState(streamId: String?): Boolean =
                if (streamId == null && failDeletion) false else super.commitAutoShareState(streamId)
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

    @Test fun reportTransportChecksGuardBeforeOpeningConnection() {
        val transport = OkHttpDiagnosticsTransport()
        try {
            transport.uploadReport("https://127.0.0.1:1", RECORD.toByteArray()) { false }
            fail("expected cancellation")
        } catch (_: java.util.concurrent.CancellationException) {
            // Guard denied the send.
        }
    }

    @Test fun cancelReportUploadsAbortsInFlightOkHttpCall() {
        val transport = OkHttpDiagnosticsTransport()
        val executor = Executors.newSingleThreadExecutor()
        try {
            ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
                server.soTimeout = 10_000
                val upload = executor.submit<Int> {
                    transport.uploadReport("https://127.0.0.1:${server.localPort}", RECORD.toByteArray()) { true }
                }
                server.accept().use {
                    transport.cancelReportUploads()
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
            override fun commitAutoShareState(streamId: String?): Boolean =
                if (streamId == null && failDeletion) false else super.commitAutoShareState(streamId)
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
        var beforeReport: () -> Unit = {}
        var afterReport: () -> Unit = {}
        var cancellations = 0
        var mintUrl = INGEST_URL
        var mintExpiry: Long? = null
        /** Statuses for successive continuous uploads; [OFFLINE] raises an IOException. */
        val continuousStatuses = ArrayDeque<Int>()

        override fun uploadReport(ingestBaseUrl: String, gzippedPayload: ByteArray, canProceed: () -> Boolean): Int {
            beforeReport()
            if (!canProceed()) throw java.util.concurrent.CancellationException()
            reportBodies += gzippedPayload
            afterReport()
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
