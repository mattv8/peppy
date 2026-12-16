package dev.peppy.mobile.diagnostics

import android.content.Context
import android.net.Uri
import androidx.annotation.VisibleForTesting
import dev.peppy.mobile.BuildConfig
import dev.peppy.mobile.gateway.NativeGateway
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.isActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

internal data class DiagnosticsState(
    val bytes: Long = 0,
    val dropped: Long = 0,
    val oldestEventAtMs: Long? = null,
    val newestEventAtMs: Long? = null,
    val busy: Boolean = false,
    val error: DiagnosticsError? = null,
    val canSendReport: Boolean = false,
    val ingestHost: String? = null,
    val canAutoShare: Boolean = false,
    val autoShareEnabled: Boolean = false,
    val autoShareExpiresAtMs: Long? = null,
)

internal enum class DiagnosticsError { STORAGE, EXPORT, CLEAR, UPLOAD, AUTO_SHARE }

internal data class DiagnosticsReportResult(val reportId: String, val receivedEvents: Int)

/** Enrollment facts: enrolled, shared keys ready, and the (origin to bearer) pair when account access is available. */
internal typealias EnrollmentContext = Triple<Boolean, Boolean, Pair<String, String>?>

internal interface DiagnosticsRevocationStore {
    fun markRevoked(streamId: String): Boolean
    fun isRevoked(streamId: String): Boolean
}

private val REVOCATION_STREAM_ID = Regex("[A-Za-z0-9_-]{1,128}")

/**
 * Sentinel of revoked stream ids, one per `\n`-terminated line. Fails closed: any read problem, a malformed or
 * unterminated file, or a directory counts as revoked. Only a confirmed-absent file is treated as empty.
 */
internal class FileDiagnosticsRevocationStore(
    private val file: File,
    /** Must be atomic. Throwing (for example [AtomicMoveNotSupportedException]) fails the write closed instead of falling back. */
    private val moveAtomically: (Path, Path) -> Unit = { source, target ->
        Files.move(source, target, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE)
    },
) : DiagnosticsRevocationStore {
    override fun isRevoked(streamId: String): Boolean {
        // Not exists(): that is false on a permission failure too. Only NoSuchFileException proves absence.
        val bytes = try {
            Files.readAllBytes(file.toPath())
        } catch (_: NoSuchFileException) {
            return false
        } catch (_: Throwable) {
            return true
        }
        val entries = parseRevocationEntries(bytes) ?: return true
        return streamId in entries
    }

    /** Rewrites the whole sentinel through a temp file and an atomic move, so a crash never leaves a half-written list. */
    override fun markRevoked(streamId: String): Boolean {
        if (!REVOCATION_STREAM_ID.matches(streamId)) return false
        val tmp = File(file.parentFile, "${file.name}.tmp")
        return try {
            file.parentFile?.mkdirs()
            // Unreadable or malformed existing state aborts the write, so the failure surfaces instead of dropping ids.
            val existing = readExistingEntries() ?: return false
            val entries = (existing + streamId).distinct()
            FileOutputStream(tmp).use { output ->
                output.write(entries.joinToString("\n", postfix = "\n").toByteArray(Charsets.UTF_8))
                output.flush()
                output.fd.sync()
            }
            replaceAtomically(tmp, file)
            true
        } catch (_: Throwable) {
            try { tmp.delete() } catch (_: Throwable) {}
            false
        }
    }

    /** The ids already recorded: empty when the file is confirmed absent, null when it cannot be read or parsed. */
    private fun readExistingEntries(): List<String>? = try {
        parseRevocationEntries(Files.readAllBytes(file.toPath()))
    } catch (_: NoSuchFileException) {
        emptyList()
    } catch (_: Throwable) {
        null
    }

    private fun replaceAtomically(source: File, target: File) = moveAtomically(source.toPath(), target.toPath())

    /** Strict parse: valid UTF-8, `\n`-terminated when non-empty, and every line a valid stream id. Null when malformed. */
    private fun parseRevocationEntries(bytes: ByteArray): List<String>? {
        if (bytes.isEmpty()) return emptyList()
        val text = try {
            Charsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(bytes))
                .toString()
        } catch (_: CharacterCodingException) {
            return null
        }
        if (!text.endsWith("\n")) return null
        val lines = text.removeSuffix("\n").split("\n")
        return lines.takeIf { parsed -> parsed.all { REVOCATION_STREAM_ID.matches(it) } }
    }
}

internal object DiagnosticsController {
    private const val HOSTED_ORIGIN = "https://peppy.pro"
    private const val NANOS_PER_MILLI = 1_000_000L
    private const val MILLIS_PER_SECOND = 1_000L
    private const val MAX_GRANT_LIFETIME_MS = (604_800L + 300L) * MILLIS_PER_SECOND
    /** Upload failure backoff: 1, 2, 4, 8, then 15 minutes, held at the last step. */
    private val BACKOFF_STEPS_MS = longArrayOf(60_000L, 120_000L, 240_000L, 480_000L, 900_000L)

    /** Everything the controller operates on, installed once. The spool is the same instance the log writes into. */
    private class Services(
        val preferences: DiagnosticsPreferences,
        val log: DiagnosticsLog,
        val spool: DiagnosticsUploadSpool,
        val grantStore: DiagnosticsGrantStore,
        val transport: DiagnosticsTransport,
        val configuredIngestUrl: String,
        val enrollment: () -> EnrollmentContext,
        val enrolledOrigin: () -> String?,
        val scheduler: (Boolean) -> Unit,
        val nowMs: () -> Long,
        val revocationStore: DiagnosticsRevocationStore,
        val expiryScope: CoroutineScope,
    )

    private val mutableState = MutableStateFlow(DiagnosticsState())
    val state: StateFlow<DiagnosticsState> = mutableState
    @Volatile private var services: Services? = null
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var exportUri: Uri? = null
    private val exportGeneration = AtomicLong()
    private val activeOperations = AtomicLong()
    /** Serializes grant, upload, clear and lifecycle work. Wipes from non-suspending callers use [autoShareEpoch] instead. */
    private val autoShareLock = Mutex()
    private val removalLock = Mutex()
    @Volatile private var removalPending = false
    private val removalGeneration = AtomicLong()
    private val autoShareEpoch = AtomicLong()
    private val activeExpiresAtMs = AtomicLong()
    private var expiryJob: Job? = null
    /** Orders a grant write against a concurrent wipe, so a wipe never leaves a grant it did not see. */
    private val epochMonitor = Any()
    @Volatile private var autoShareDisabled = false
    @Volatile private var nextAllowedFlushMs = 0L
    @Volatile private var backoffStep = 0

    fun initialize(context: Context) {
        if (services != null) return
        val app = context.applicationContext
        val spool = DiagnosticsUploadSpool(app)
        lateinit var log: DiagnosticsLog
        log = DiagnosticsLog(app, spool = spool) { bytes, dropped, error ->
            val range = log.retainedTimeRangeMs()
            mutableState.update { state -> state.copy(bytes = bytes, dropped = dropped,
                oldestEventAtMs = range?.first, newestEventAtMs = range?.second, error = error ?: state.error) }
        }
        install(
            Services(
                preferences = DiagnosticsPreferences(app),
                log = log,
                spool = spool,
                grantStore = DiagnosticsGrantStore(app),
                transport = OkHttpDiagnosticsTransport(),
                configuredIngestUrl = BuildConfig.PEPPY_DIAGNOSTICS_INGEST_URL,
                enrollment = { enrollmentContext(app) },
                enrolledOrigin = { NativeGateway.status(app).let { if (it.enrolled) it.origin else null } },
                scheduler = { on -> if (on) DiagnosticsAutoShareWorker.schedule(app) else DiagnosticsAutoShareWorker.cancel(app) },
                nowMs = System::currentTimeMillis,
                revocationStore = FileDiagnosticsRevocationStore(File(app.noBackupFilesDir, "diagnostics-revoked-streams")),
                expiryScope = CoroutineScope(SupervisorJob() + Dispatchers.Default),
            ),
        )
        // Keystore and gateway reads may be slow, so startup restoration runs off the caller's thread.
        scope.launch {
            if (removalPending) retryDeviceRemoval(services ?: return@launch)
            restoreAutoShare()
            refreshEnrollment()
        }
    }

    /** Test seam: installs injected collaborators, restores any grant synchronously, and reads enrollment once. */
    @VisibleForTesting
    internal fun initializeForTest(
        context: Context,
        preferences: DiagnosticsPreferences,
        log: DiagnosticsLog,
        spool: DiagnosticsUploadSpool,
        grantStore: DiagnosticsGrantStore,
        transport: DiagnosticsTransport,
        configuredIngestUrl: String,
        enrolledContextProvider: () -> EnrollmentContext,
        scheduler: (Boolean) -> Unit,
        nowMs: () -> Long,
        revocationStore: DiagnosticsRevocationStore = FileDiagnosticsRevocationStore(File(context.noBackupFilesDir, "diagnostics-revoked-streams")),
        expiryDispatcher: CoroutineDispatcher = Dispatchers.Default,
    ) {
        install(Services(preferences, log, spool, grantStore, transport, configuredIngestUrl, enrolledContextProvider,
            { enrolledContextProvider().let { if (it.first) it.third?.first else null } }, scheduler, nowMs,
            revocationStore, CoroutineScope(SupervisorJob() + expiryDispatcher)))
        if (removalPending) scope.launch { services?.let { retryDeviceRemoval(it) } }
        restoreAutoShare()
        refreshEnrollment()
    }

    private fun install(next: Services) = synchronized(epochMonitor) {
        services?.expiryScope?.cancel()
        expiryJob = null
        activeExpiresAtMs.set(0L)
        removalPending = runCatching { next.preferences.removalPending() }.getOrDefault(true)
        autoShareDisabled = removalPending
        services = next
        nextAllowedFlushMs = 0
        backoffStep = 0
        next.spool.setActive(false)
        val ingestHost = parseDiagnosticsIngestUrl(next.configuredIngestUrl)?.hostDisplay
        mutableState.value = DiagnosticsState(ingestHost = ingestHost, canSendReport = ingestHost != null && !removalPending,
            error = if (removalPending) DiagnosticsError.CLEAR else null)
        SyncDiagnostics.configureRuntime(true) { line ->
            enforceExpiryIfDue()
            next.log.record(line)
        }
        next.log.initialize()
        next.log.setEnabled(true)
    }

    private fun enrollmentContext(context: Context): EnrollmentContext {
        val status = NativeGateway.status(context)
        val credential = NativeGateway.accountCredential(context)
        return Triple(status.enrolled, status.sharedKeysReady, credential?.let { it.origin to it.bearerToken })
    }

    /** Restore only a grant with a matching consent binding and no contradictory legacy marker. */
    private fun restoreAutoShare(): Unit = synchronized(epochMonitor) {
        val s = services ?: return
        if (removalPending) return
        val grant = s.grantStore.read() ?: run {
            if (s.preferences.autoShareStreamId() != null) turnAutoShareOff(s)
            return
        }
        if (autoShareDisabled || s.enrolledOrigin() != HOSTED_ORIGIN || !s.preferences.legacyAllowsAutoShare() ||
            s.preferences.autoShareStreamId() != grant.streamId ||
            s.revocationStore.isRevoked(grant.streamId) ||
            !validGrant(s, grant.ingestUrl, grant.expiresAtMs)) {
            turnAutoShareOff(s)
            return
        }
        activateAutoShare(s, grant.expiresAtMs)
        s.scheduler(true)
    }

    private fun refreshEnrollment() {
        val s = services ?: return
        refreshEnrollmentContext(s.enrolledOrigin())
    }

    /** Updates what the settings UI may offer. Report needs only a configured ingest host; Auto-share needs the hosted origin. */
    fun refreshEnrollmentContext(enrolledOrigin: String?) {
        enforceExpiryIfDue()
        mutableState.update { state ->
            val hasIngest = state.ingestHost != null && !removalPending
            state.copy(canSendReport = hasIngest, canAutoShare = hasIngest && enrolledOrigin == HOSTED_ORIGIN)
        }
    }

    suspend fun export(): Uri? {
        val activeLog = services?.log ?: return null
        if (removalPending) return null
        val requestGeneration = exportGeneration.get()
        beginOperation()
        return try {
            val uri = activeLog.export()
            synchronized(epochMonitor) {
                if (removalPending || requestGeneration != exportGeneration.get()) return null
                exportUri = uri
            }
            mutableState.update { it.copy(error = if (uri == null) DiagnosticsError.EXPORT else null) }
            uri
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            mutableState.update { it.copy(error = DiagnosticsError.EXPORT) }
            null
        } finally {
            endOperation()
        }
    }

    /**
     * One-click report of the retained logs. Works on locked and unlocked screens and never needs a grant.
     * Returns null, with [DiagnosticsError.UPLOAD], when there is nothing to send or the upload is not accepted.
     */
    suspend fun sendReport(category: DiagnosticReportCategory): DiagnosticsReportResult? {
        val s = services ?: return null
        if (removalPending) return null
        val generation = exportGeneration.get()
        beginOperation()
        return try {
            val result = withContext(Dispatchers.IO) { uploadReport(s, category) }
            synchronized(epochMonitor) {
                if (removalPending || generation != exportGeneration.get()) null else result
            }
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            reportFailed()
        } finally {
            endOperation()
        }
    }

    private suspend fun uploadReport(s: Services, category: DiagnosticReportCategory): DiagnosticsReportResult? {
        val generation = exportGeneration.get()
        val endpoint = parseDiagnosticsIngestUrl(s.configuredIngestUrl) ?: return reportFailed()
        val lines = s.log.readRetainedReportLines()
        if (removalPending || generation != exportGeneration.get()) return null
        if (lines.isEmpty()) return reportFailed()
        val reportId = generateReportId()
        val payload = serializeBoundedGzipped(
            records = lines,
            appVersion = BuildConfig.VERSION_NAME,
            sourceCommit = BuildConfig.PEPPY_SOURCE_COMMIT,
            nativeProfile = BuildConfig.PEPPY_NATIVE_PROFILE,
            environment = if (BuildConfig.DEBUG) "development" else "production",
            kind = DiagnosticsOtlpKind.Report(reportId, category),
            nowEpochNanos = s.nowMs() * NANOS_PER_MILLI,
        )
        val status = try {
            s.transport.uploadReport(endpoint.baseUrl, payload.gzipBytes) {
                !removalPending && generation == exportGeneration.get()
            }
        } catch (error: CancellationException) {
            if (!currentCoroutineContext().isActive) throw error
            if (removalPending || generation != exportGeneration.get()) return null
            throw error
        } catch (error: Exception) {
            if (removalPending || generation != exportGeneration.get()) return null
            throw error
        }
        return synchronized(epochMonitor) {
            if (removalPending || generation != exportGeneration.get()) return@synchronized null
            if (status !in 200..299) return@synchronized reportFailed()
            mutableState.update { it.copy(error = null) }
            DiagnosticsReportResult(reportId, payload.emittedEvents)
        }
    }

    private fun reportFailed(): DiagnosticsReportResult? {
        mutableState.update { it.copy(error = DiagnosticsError.UPLOAD) }
        return null
    }

    /**
     * Turns Auto-share on with a 7-day grant or off by wiping the grant and spool. Local recording continues.
     */
    suspend fun setAutoShare(context: Context, enabled: Boolean): Boolean = withContext(Dispatchers.IO) {
        initialize(context)
        val s = services ?: return@withContext false
        beginOperation()
        try {
            autoShareLock.withLock {
                if (enabled) {
                    enableAutoShare(s)
                } else {
                    turnAutoShareOff(s)
                }
            }
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            autoShareFailed()
        } finally {
            endOperation()
        }
    }

    private suspend fun enableAutoShare(s: Services): Boolean {
        if (removalPending) return autoShareFailed()
        val epoch = autoShareEpoch.get()
        val (enrolled, keysReady, origin) = withContext(Dispatchers.IO) { s.enrollment() }
        if (!enrolled || !keysReady || origin == null || origin.first != HOSTED_ORIGIN) return autoShareFailed()
        val minted = withContext(Dispatchers.IO) { s.transport.mintGrant(origin.second, HOSTED_ORIGIN) } ?: return autoShareFailed()
        val ingest = parseDiagnosticsIngestUrl(minted.ingestUrl) ?: return autoShareFailed()
        val expiresAtMs = try {
            Math.multiplyExact(minted.expiresAtEpochSeconds, MILLIS_PER_SECOND)
        } catch (_: ArithmeticException) {
            return autoShareFailed()
        }
        if (!validGrant(s, minted.ingestUrl, expiresAtMs)) return autoShareFailed()
        synchronized(epochMonitor) {
            if (removalPending || autoShareEpoch.get() != epoch || s.enrollment() != Triple(enrolled, keysReady, origin)) return false
            try {
                if (runCatching { s.spool.clear() }.isFailure) return autoShareFailed()
                val grant = DiagnosticsStoredGrant(minted.grantToken, expiresAtMs, UUID.randomUUID().toString(), ingest.baseUrl)
                s.grantStore.write(grant)
                if (!s.preferences.commitAutoShareState(grant.streamId)) {
                    s.grantStore.clear()
                    return autoShareFailed()
                }
                activateAutoShare(s, expiresAtMs)
                s.scheduler(true)
                autoShareDisabled = false
                mutableState.update { it.copy(error = null) }
            } catch (error: Exception) {
                turnAutoShareOff(s)
                throw error
            }
        }
        return true
    }

    private fun validGrant(s: Services, ingestUrl: String, expiresAtMs: Long): Boolean {
        val configured = parseDiagnosticsIngestUrl(s.configuredIngestUrl) ?: return false
        val actual = parseDiagnosticsIngestUrl(ingestUrl) ?: return false
        val now = s.nowMs()
        return configured.hostDisplay.equals(actual.hostDisplay, ignoreCase = true) &&
            expiresAtMs > now && expiresAtMs - now in 1..MAX_GRANT_LIFETIME_MS
    }

    private fun autoShareFailed(): Boolean {
        mutableState.update { it.copy(error = DiagnosticsError.AUTO_SHARE) }
        return false
    }

    /** Feed the spool from the next record onward without restarting local recording. */
    private fun activateAutoShare(s: Services, expiresAtMs: Long) {
        s.spool.setActive(true)
        mutableState.update { it.copy(autoShareEnabled = true, autoShareExpiresAtMs = expiresAtMs) }
        activeExpiresAtMs.set(expiresAtMs)
        expiryJob?.cancel()
        expiryJob = s.expiryScope.launch {
            // Rearms on every wake, so an early wakeup or a backward clock shift waits out the remaining time.
            while (isActive) {
                val exp = activeExpiresAtMs.get()
                if (exp <= 0L) break
                val remaining = exp - s.nowMs()
                if (remaining <= 0L) {
                    // A false result with the deadline unchanged means the clock moved backward; recompute the delay.
                    if (enforceExpiryIfDue() || activeExpiresAtMs.get() != exp) break
                    continue
                }
                delay(remaining)
            }
        }
    }

    /**
     * Fences Auto-share in memory on the caller's thread, then launches the persistent wipe off it. Returns true when
     * this call performed the expiry.
     */
    internal fun enforceExpiryIfDue(): Boolean {
        val s = services ?: return false
        val exp = activeExpiresAtMs.get()
        if (exp <= 0L || s.nowMs() < exp) return false
        val expired = synchronized(epochMonitor) {
            if (services !== s || activeExpiresAtMs.get() != exp || s.nowMs() < exp) return@synchronized null
            activeExpiresAtMs.set(0L)
            bumpEpoch()
            autoShareDisabled = true
            expiryJob?.cancel()
            expiryJob = null
            s.spool.setActive(false)
            s.transport.cancelContinuousUploads()
            try { s.scheduler(false) } catch (_: Exception) { }
            mutableState.update { it.copy(autoShareEnabled = false, autoShareExpiresAtMs = null) }
            true
        }
        if (expired == true) s.expiryScope.launch(Dispatchers.IO) { wipeAfterExpiry(s) }
        return expired == true
    }

    /**
     * Persistent half of an expiry, skipped when the service was replaced or Auto-share was granted again.
     */
    private fun wipeAfterExpiry(s: Services) {
        synchronized(epochMonitor) {
            if (services !== s || !autoShareDisabled) return
            val oldStreamId = runCatching { s.grantStore.read()?.streamId }.getOrNull() ?: s.preferences.autoShareStreamId()
            val grantCleared = runCatching { s.grantStore.clear() }.getOrDefault(false)
            val spoolCleared = runCatching { s.spool.clear() }.isSuccess
            val prefCommitted = runCatching { s.preferences.commitAutoShareState(null) }.getOrDefault(false)
            val revocationFailed = !grantCleared && !prefCommitted && oldStreamId != null &&
                !s.revocationStore.markRevoked(oldStreamId)
            val failed = !grantCleared || !spoolCleared || !prefCommitted
            if (revocationFailed || failed) {
                mutableState.update { it.copy(error = if (revocationFailed) DiagnosticsError.STORAGE else DiagnosticsError.AUTO_SHARE) }
            }
        }
    }

    /** Wipes the grant, spool and schedule. Retained local log files are kept. */
    private fun turnAutoShareOff(s: Services): Boolean = synchronized(epochMonitor) {
        val oldStreamId = runCatching { s.grantStore.read()?.streamId }.getOrNull() ?: s.preferences.autoShareStreamId()
        bumpEpoch()
        autoShareDisabled = true
        activeExpiresAtMs.set(0L)
        expiryJob?.cancel()
        expiryJob = null
        s.transport.cancelContinuousUploads()
        val grantCleared = runCatching { s.grantStore.clear() }.getOrDefault(false)
        val spoolCleared = runCatching { s.spool.clear() }.isSuccess
        val prefCommitted = runCatching { s.preferences.commitAutoShareState(null) }.getOrDefault(false)
        // Double failure: the emergency revocation is the only durable record that this stream must not restore.
        val revocationFailed = !grantCleared && !prefCommitted && oldStreamId != null &&
            !s.revocationStore.markRevoked(oldStreamId)
        try { s.scheduler(false) } catch (_: Exception) { }
        resetBackoff()
        val failed = !grantCleared || !spoolCleared || !prefCommitted
        mutableState.update { it.copy(autoShareEnabled = false, autoShareExpiresAtMs = null,
            error = when {
                revocationFailed -> DiagnosticsError.STORAGE
                failed -> DiagnosticsError.AUTO_SHARE
                else -> it.error
            }) }
        !failed
    }

    private fun bumpEpoch() {
        synchronized(epochMonitor) { autoShareEpoch.incrementAndGet() }
    }

    /** Clears the retained logs. Auto-share, if active, is turned off first, and its grant and spool are wiped. */
    suspend fun clear() {
        val s = services ?: return
        if (removalPending) {
            retryDeviceRemoval(s)
            return
        }
        synchronized(epochMonitor) {
            exportGeneration.incrementAndGet()
            exportUri = null
        }
        s.transport.cancelReportUploads()
        beginOperation()
        try {
            autoShareLock.withLock {
                bumpEpoch()
                turnAutoShareOff(s)
                s.log.clear()
            }
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            mutableState.update { it.copy(error = DiagnosticsError.CLEAR) }
        } finally {
            endOperation()
        }
    }

    /**
     * Drains at most one spool batch to the continuous endpoint. Failed uploads never schedule an immediate follow-up:
     * 5xx and offline attempts back off, 401/403 turn Auto-share off, and other 4xx drop the batch.
     */
    suspend fun flushSpoolOnce(context: Context? = null) {
        context?.let { initialize(it) }
        val s = services ?: return
        autoShareLock.withLock {
            if (!mutableState.value.autoShareEnabled || autoShareDisabled) return
            val grant = s.grantStore.read() ?: return
            if (s.nowMs() >= grant.expiresAtMs) {
                turnAutoShareOff(s)
                return
            }
            if (s.nowMs() < nextAllowedFlushMs) return
            val batch = s.spool.peekBatch()
            if (batch.isEmpty()) return
            val epoch = autoShareEpoch.get()
            val payload = serializeBoundedGzipped(
                records = batch,
                appVersion = BuildConfig.VERSION_NAME,
                sourceCommit = BuildConfig.PEPPY_SOURCE_COMMIT,
                nativeProfile = BuildConfig.PEPPY_NATIVE_PROFILE,
                environment = if (BuildConfig.DEBUG) "development" else "production",
                kind = DiagnosticsOtlpKind.Continuous(grant.streamId),
                nowEpochNanos = s.nowMs() * NANOS_PER_MILLI,
            )
            if (autoShareEpoch.get() != epoch || !mutableState.value.autoShareEnabled || autoShareDisabled) return
            if (payload.gzipBytes.isEmpty() && payload.consumedLines > 0) {
                s.spool.acknowledgeDrained(payload.consumedLines)
                return
            }
            val status = try {
                withContext(Dispatchers.IO) {
                    s.transport.uploadContinuous(grant.ingestUrl, grant.grantToken, payload.gzipBytes) {
                        // The deadline is checked here, right before the send, not only when the batch was picked.
                        val notExpired = s.nowMs() < grant.expiresAtMs
                        if (!notExpired) enforceExpiryIfDue()
                        autoShareEpoch.get() == epoch && mutableState.value.autoShareEnabled && !autoShareDisabled && notExpired
                    }
                }
            } catch (error: CancellationException) {
                if (!currentCoroutineContext().isActive) throw error
                return
            } catch (_: IOException) {
                null
            }
            // A wipe during the upload has already cleared the spool; nothing here may acknowledge or back off.
            if (autoShareEpoch.get() != epoch) return
            handleFlushStatus(s, status, payload.consumedLines)
        }
    }

    private fun handleFlushStatus(s: Services, status: Int?, batchSize: Int) {
        when {
            status == null -> advanceBackoff(s)
            status == 401 || status == 403 -> turnAutoShareOff(s)
            status in 200..299 || status in 400..499 -> {
                s.spool.acknowledgeDrained(batchSize)
                resetBackoff()
            }
            else -> advanceBackoff(s)
        }
    }

    private fun resetBackoff() {
        nextAllowedFlushMs = 0
        backoffStep = 0
    }

    private fun advanceBackoff(s: Services) {
        nextAllowedFlushMs = s.nowMs() + BACKOFF_STEPS_MS[backoffStep]
        backoffStep = (backoffStep + 1).coerceAtMost(BACKOFF_STEPS_MS.lastIndex)
    }

    /**
     * Wipes Auto-share when it is active or a grant is stored. Safe to call before initialization (a no-op), so the
     * account sign-out and enrollment-archive paths can call it unconditionally.
     */
    fun wipeAutoShareIfInitialized() {
        synchronized(epochMonitor) {
            bumpEpoch()
            val s = services ?: return
            if (!mutableState.value.autoShareEnabled && s.grantStore.read() == null &&
                s.preferences.autoShareStreamId() == null) return
            turnAutoShareOff(s)
        }
    }

    /** Fence sharing and exports immediately; cleanup runs independently of an in-flight mint or upload. */
    fun wipeOnDeviceRemoval() {
        val s = services ?: return
        synchronized(epochMonitor) {
            removalPending = true
            removalGeneration.incrementAndGet()
            exportGeneration.incrementAndGet()
            exportUri = null
            bumpEpoch()
            autoShareDisabled = true
            activeExpiresAtMs.set(0L)
            expiryJob?.cancel()
            expiryJob = null
            s.spool.setActive(false)
            s.transport.cancelContinuousUploads()
            s.transport.cancelReportUploads()
            try { s.scheduler(false) } catch (_: Exception) { }
            val persisted = runCatching { s.preferences.setRemovalPending(true) }.getOrDefault(false)
            turnAutoShareOff(s)
            mutableState.update { it.copy(autoShareEnabled = false, autoShareExpiresAtMs = null,
                canSendReport = false, canAutoShare = false,
                error = if (persisted) DiagnosticsError.CLEAR else DiagnosticsError.STORAGE) }
        }
        scope.launch { retryDeviceRemoval(s) }
    }

    private suspend fun retryDeviceRemoval(s: Services) = removalLock.withLock {
        val generation = removalGeneration.get()
        if (services !== s || !removalPending) return@withLock
        val sharingCleared = turnAutoShareOff(s)
        val logsCleared = try { s.log.clear() } catch (_: Exception) { false }
        synchronized(epochMonitor) {
            if (services !== s || removalGeneration.get() != generation) return@synchronized
            val cleared = sharingCleared && logsCleared &&
                runCatching { s.preferences.setRemovalPending(false) }.getOrDefault(false)
            if (cleared) {
                removalPending = false
                mutableState.update { it.copy(error = null) }
            } else {
                mutableState.update { it.copy(error = DiagnosticsError.CLEAR) }
            }
        }
        if (!removalPending) refreshEnrollment()
    }

    fun isExportCurrent(uri: Uri): Boolean = !removalPending && uri == exportUri

    fun clearUploadError() {
        mutableState.update { if (it.error == DiagnosticsError.UPLOAD) it.copy(error = null) else it }
    }

    private fun beginOperation() {
        activeOperations.incrementAndGet()
        mutableState.update { it.copy(busy = true, error = null) }
    }

    private fun endOperation() {
        if (activeOperations.decrementAndGet() == 0L) mutableState.update { it.copy(busy = false) }
    }
}
