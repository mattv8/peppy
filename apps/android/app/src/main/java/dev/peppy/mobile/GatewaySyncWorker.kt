package dev.peppy.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import dev.peppy.mobile.account.AccountAccessState
import dev.peppy.mobile.contacts.ContactPhotoTransfer
import dev.peppy.mobile.contacts.ContactSyncHost
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.DiagnosticsController
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.gateway.GatewayHttp
import dev.peppy.mobile.gateway.PassRevokedRoster
import dev.peppy.mobile.gateway.RevokedRoster
import dev.peppy.mobile.gateway.loadRevokedRoster
import dev.peppy.mobile.gateway.retireRevokedForDispatch
import dev.peppy.mobile.gateway.retireRevokedWriters
import dev.peppy.mobile.gateway.GatewayPolicyHost
import dev.peppy.mobile.gateway.GatewayStateStore
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.gateway.ServerReachabilityState
import dev.peppy.mobile.messagingapp.MessagingAppSync
import dev.peppy.mobile.pluginrules.PluginRulesNotifier
import dev.peppy.mobile.pluginrules.toPluginRulesNotice
import dev.peppy.mobile.mms.AndroidMmsCarrier
import dev.peppy.mobile.mms.MMS_ACCOUNT_PAUSED_REASON
import dev.peppy.mobile.mms.MmsDispatcher
import dev.peppy.mobile.mms.MmsLimits
import dev.peppy.mobile.mms.MmsMediaTransfer
import dev.peppy.mobile.mms.MmsPreferences
import dev.peppy.mobile.mms.MmsRemoteQuota
import dev.peppy.mobile.mms.MmsTransferHealth
import dev.peppy.mobile.mms.mmsReceiveGranted
import dev.peppy.mobile.sms.AndroidSmsCarrier
import dev.peppy.mobile.sms.SmsCallbackReconciler
import dev.peppy.mobile.sms.SmsCallbackStore
import dev.peppy.mobile.sms.SmsDispatcher
import dev.peppy.mobile.sms.smsReadGranted
import dev.peppy.mobile.telephony.SimRoutes
import java.io.IOException
import java.util.TimeZone
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONException
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativePhoneRulesNotice
import uniffi.peppy_mobile_bindings.NativePhoneRulesReport

internal fun <T : Any> replaySmsAndMmsCallbacks(openClient: () -> T?, replaySms: (T) -> Unit, replayMms: (T) -> Unit) {
    openClient()?.let(replaySms)
    // SMS replay can retire the client; reopen before MMS replay to avoid using a disposed client.
    openClient()?.let(replayMms)
}

class GatewaySyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    /** Set only when this attempt ran [GatewaySync.run]; a pass that returned earlier has no value. */
    private var passProgress: Boolean? = null

    /** One-time and periodic passes share the core; never run two passes concurrently. */
    override suspend fun doWork(): Result = PASS.withLock {
        withContext(Dispatchers.IO) {
            val job = currentCoroutineContext()[kotlinx.coroutines.Job]
            if (!SyncDiagnostics.enabled) return@withContext runPass(job)
            val metadata = gatewayDiagnosticMetadata()
            val traceId = SyncDiagnostics.newTraceId()
            SyncDiagnostics.withTrace(traceId) {
                SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START, SyncTraceField.PARENT_ID to metadata.parent, SyncTraceField.TRACE_ID to metadata.requestTrace, SyncTraceField.ENQUEUED_MS to (metadata.enqueuedMs ?: 0L), SyncTraceField.ATTEMPT to runAttemptCount.toLong(), *metadata.delayFields())
                try {
                    runPass(job).also { result ->
                        val outcome = when (result) {
                            Result.success() -> GATEWAY_OUTCOME_SUCCESS
                            Result.retry() -> GATEWAY_OUTCOME_RETRY
                            else -> GATEWAY_OUTCOME_FAILURE
                        }
                        val progress = passProgress?.let { arrayOf(SyncTraceField.PROGRESS to if (it) 1L else 0L) }.orEmpty()
                        SyncDiagnostics.record(SyncTraceEvent.GATEWAY_END, SyncTraceField.SUCCESS to if (outcome == GATEWAY_OUTCOME_SUCCESS) 1 else 0, SyncTraceField.OUTCOME to outcome, *progress)
                    }
                } catch (error: Throwable) {
                    SyncDiagnostics.record(SyncTraceEvent.GATEWAY_END, SyncTraceField.SUCCESS to 0, SyncTraceField.OUTCOME to GATEWAY_OUTCOME_THROW)
                    throw error
                }
            }
        }
    }

    private fun runPass(job: kotlinx.coroutines.Job?): Result {
        val stateStore = GatewayStateStore(applicationContext)
        stateStore.migrateRejectionPolicy(System.currentTimeMillis())
        stateStore.clearStaleSetupProgress()
        val captureHint = GatewayWork.beginPass(applicationContext)
        val result = pass(captureHint, job, stateStore)
        if (result == Result.success()) GatewayWork.finishPass()
        return result
    }

    private fun pass(captureHint: Boolean, job: kotlinx.coroutines.Job?, stateStore: GatewayStateStore): Result {
        val callbacks = SmsCallbackStore(applicationContext)
        val mmsCallbacks = MmsCallbackStore(applicationContext)
        callbacks.purgeOlderThan(TimeUnit.DAYS.toMillis(7))
        // File cleanup is safe before a session opens: it never deletes a durable core attempt.
        mmsCallbacks.cleanup()
        // Callback aggregates owed to the core (crash between callback and core write).
        replaySmsAndMmsCallbacks(
            openClient = { NativeGateway.open(applicationContext) },
            replaySms = { SmsCallbackReconciler.replay(it, callbacks) },
            replayMms = { MmsCallbackReconciler.replay(it, mmsCallbacks) },
        )
        MmsCaptureWork.ensurePeriodic(applicationContext)
        SmsCaptureWork.ensurePeriodic(applicationContext)
        val smsReadGranted = ContextCompat.checkSelfPermission(applicationContext, Manifest.permission.READ_SMS) ==
            PackageManager.PERMISSION_GRANTED
        if (GatewayWork.shouldEnqueueSmsCapture(captureHint, smsReadGranted)) SmsCaptureWork.enqueue(applicationContext)
        // Not enrolled, database unopenable, or shared vault locked: nothing can be synced yet.
        val session = NativeGateway.session(applicationContext) ?: return Result.success()
        session.client.publishSendCancellationCapability(true)
        republishPhoneRulesCapability { session.client.publishPhoneRulesCapability(System.currentTimeMillis()) }
        val sendGranted = ContextCompat.checkSelfPermission(applicationContext, Manifest.permission.SEND_SMS) ==
            PackageManager.PERMISSION_GRANTED
        val routes = SimRoutes.current()
        val hostPolicy = GatewayPolicyHost(applicationContext)
        val policy = hostPolicy.decision(smsAvailable = sendGranted)
        val dismissalStatus = NotificationDismissalStatus(NativeNotificationDismissalStatusCore(session.client))
        val mmsEnabled = MmsPreferences(applicationContext).enabled && policy?.captureMms == true
        val mmsReceiveGranted = smsReadGranted && ContextCompat.checkSelfPermission(
            applicationContext,
            Manifest.permission.RECEIVE_MMS,
        ) == PackageManager.PERMISSION_GRANTED
        val binding = session.reachabilityBinding()
        val gatewayHttp = GatewayHttp(session.origin, session.bearerToken) { response ->
            ServerReachabilityState.recordResponse(binding, response)
        }
        val carrierDispatch = CarrierDispatchPass()
        // One `/v1/devices` read per gateway pass at most; the phone-rules phase and dispatch share it.
        val revocations = PassRevocationWiring(
            session.client,
            loadRoster = { loadRevokedRoster(applicationContext) },
            permitted = { job?.isActive != false },
            nowMs = System::currentTimeMillis,
        )
        val sync = GatewaySync(
            transport = SyncTransport(
                client = session.client,
                http = gatewayHttp,
                state = stateStore,
                deviceId = session.deviceId,
                capabilities = org.json.JSONObject(),
                capabilitiesProvider = {
                    SimRoutes.capabilityReport(routes, sendGranted, mmsEnabled, mmsReceiveGranted, session.client.mmsContentVersion()) { MmsLimits.forSubscription(applicationContext, it) }
                },
            ),
            effects = SyncEffectRunners(
            dispatch = {
                revocations.dispatchRetirement(listed = session.client.pendingCommands().isNotEmpty())
                carrierDispatch.dispatch(
                    { MmsDispatcher(applicationContext, session.client, AndroidMmsCarrier(applicationContext), routes, sendGranted, mmsEnabled,
                        currentRoutes = SimRoutes::current, mayIssueEffect = { job?.isActive != false }).dispatch(proofBlockedSink = carrierDispatch.proofBlocked) },
                    { limit -> GatewayDispatchPolicy.sms(policy?.captureSms == true) {
                        SmsDispatcher(applicationContext, session.client, AndroidSmsCarrier(applicationContext), routes, sendGranted, callbacks,
                            currentRoutes = SimRoutes::current, mayIssueEffect = { job?.isActive != false }).dispatch(limit, carrierDispatch.proofBlocked)
                    } },
                )
            },
            media = {
                // Core filters uploads per object; downloads remain eligible for carrier commands.
                val http = gatewayHttp
                val tracked = ContactPhotoTransfer(session.client, http).trackedUploadIds()
                val remoteQuota = MmsRemoteQuota(applicationContext, session.client)
                session.client.enableDeferredGatewayMedia(
                    GatewayPolicyHost.onWifi(applicationContext),
                    hostPolicy.mediaWifiOnly,
                )
                MmsMediaTransfer(
                    session.client,
                    http,
                    applicationContext.noBackupFilesDir,
                    { it in tracked },
                    gatewayHttp.attachmentProducerReady() && remoteQuota.uploadsAllowed(http),
                    { remoteQuota.pause() },
                    { remoteQuota.confirmUploadCapacity() },
                    { session.client.pendingGatewayMediaUploads() },
                    { session.client.pendingGatewayMediaDownloads() },
                ).run()
                    .also { result ->
                        MmsTransferHealth(applicationContext).record(result.failures.filterNot { it.reason == MMS_ACCOUNT_PAUSED_REASON })
                        result.failures.filter { it.operation == "upload" && it.reason != "removed" && it.reason != MMS_ACCOUNT_PAUSED_REASON }.forEach { failure ->
                            runCatching { session.client.recordGatewayMediaFailure(failure.attachmentId, failure.reason) }
                        }
                    }
            },
            contacts = { ContactSyncHost.pass(applicationContext, session) },
            contactPhotos = { ContactPhotoTransfer(session.client, gatewayHttp).run() },
            cleanupMmsCiphertext = {
                val result = session.client.cleanupUploadedGatewayMmsCiphertext(16u)
                BackgroundDiagnostics.mmsCleanup(result.marked.toLong(), result.unlinked.toLong(), result.pendingUnlink.toLong())
            },
            messagingApp = { MessagingAppSync.forGateway(applicationContext, session.client).run() },
            phoneRules = { revocations.phoneRules { runPhoneRules(applicationContext, session.client) } },
            processPendingSendCancellations = { session.client.processPendingSendCancellations() },
            publishNotificationDismissalStatus = { dismissalStatus.publish(hostPolicy.hostFacts(smsAvailable = sendGranted)) },
            notificationDismissals = { NotificationMirrorService.runPendingDismissals() },
            retireSwallowedCommands = {
                session.client.retireSwallowedCommands()
                session.client.swallowedRetirementMoreRemains()
            },
            ),
            callbacks = SyncCallbacks(
            sessionCurrent = { NativeGateway.isCurrent(applicationContext, session) },
            commitSessionState = { commit -> NativeGateway.commitForSession(applicationContext, session, commit) },
            effectPermitted = { job?.isActive != false },
            nowMs = System::currentTimeMillis,
            elapsedMs = { android.os.SystemClock.elapsedRealtime() },
            ),
        )
        val result = try {
            sync.run()
        } catch (_: GatewayAuthException) {
            if (NativeGateway.isCurrent(applicationContext, session)) DiagnosticsController.wipeAutoShareIfInitialized()
            return Result.failure()
        } catch (_: StaleGatewaySessionException) {
            return Result.success()
        }
        passProgress = result.progress
        carrierDispatch.notifyWakes(result.commandsProgressed)
        if (result.accountPaused) AccountAccessState.onPolicyDenial(applicationContext)
        runCatching { AccountAccessState.refreshIfDue(applicationContext) }
        if (result.producersReady && NativeGateway.markProducerReady(applicationContext, session)) {
            MmsCaptureWork.resumeDeferred(applicationContext)
            if (GatewayWork.shouldEnqueueMmsCapture(captureHint, mmsEnabled, mmsReceiveGranted)) MmsCaptureWork.enqueue(applicationContext)
        } else if (captureHint) {
            GatewayWork.restoreCaptureHint(applicationContext)
        }
        val historyControlPublished = GatewayWork.publishAndScheduleMessageHistory(
            session.client,
            MmsPreferences(applicationContext).sourceGeneration,
            smsAvailable = true,
            mmsAvailable = MmsPreferences(applicationContext).enabled,
            permission = smsReadGranted,
            policy = policy?.captureSms == true || policy?.captureMms == true,
            smsPermissionGranted = smsReadGranted,
            mmsPermissionGranted = mmsReceiveGranted,
            smsCaptureAllowed = smsReadGranted && policy?.captureSms == true,
            mmsCaptureAllowed = result.producersReady && mmsEnabled && mmsReceiveGranted,
            deferMmsUnavailable = !result.producersReady,
            enqueueSms = { SmsCaptureWork.enqueue(applicationContext) },
            enqueueMms = { MmsCaptureWork.enqueue(applicationContext) },
        )
        if (historyControlPublished) GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.HISTORY_CONTROL)
        result.failure?.let { failure -> ServerReachabilityState.recordFailure(binding, failure) }
        return when {
            result.failure != null -> if (runAttemptCount < MAX_ATTEMPTS) Result.retry() else Result.failure()
            else -> {
                if (result.more) GatewayWork.enqueue(applicationContext, GatewayEnqueueCause.WORKER_CONTINUATION)
                Result.success()
            }
        }
    }

    private companion object {
        const val MAX_ATTEMPTS = 5
        val PASS = Mutex()
    }
}

private const val GATEWAY_OUTCOME_SUCCESS = 1L
private const val GATEWAY_OUTCOME_RETRY = 2L
private const val GATEWAY_OUTCOME_FAILURE = 3L
private const val GATEWAY_OUTCOME_THROW = 4L

private data class GatewayWorkerDiagnostic(val parent: Long, val requestTrace: Long, val enqueuedMs: Long?, val unavailable: Boolean) {
    fun delayFields(): Array<Pair<SyncTraceField, Long>> {
        val timestamp = enqueuedMs ?: return arrayOf(SyncTraceField.UNAVAILABLE to 1L)
        val now = SyncDiagnostics.nowMs()
        return if (unavailable || now < timestamp) arrayOf(SyncTraceField.UNAVAILABLE to 1L)
        else arrayOf(SyncTraceField.DELAY_MS to (now - timestamp))
    }
}

/** Diagnostics core-error code of a failed gateway phase, shared by every phase and by the phone-rules helpers. */
internal fun gatewayErrorKind(error: Throwable): Long = when (error) {
    is MobileBindingsException.SnapshotTooLarge -> 5
    is MobileBindingsException.InvalidRequest -> 3
    is MobileBindingsException.Conflict -> 4
    is MobileBindingsException -> 9
    is IOException -> 1
    is JSONException, is NumberFormatException -> 2
    else -> 10
}

/**
 * Republishes this phone's phone-rules capability before the gateway sync is built. Cancellation is rethrown; any other
 * [Exception] is recorded as one phase record and the pass continues. A JVM [Error] is not caught here.
 */
internal fun republishPhoneRulesCapability(publish: () -> Unit) {
    try {
        publish()
    } catch (error: CancellationException) {
        throw error
    } catch (error: Exception) {
        recordPhoneRulesFailure(error)
    }
}

/** The revoked roster could not be read, so this gateway pass does not run the phone rules. It is recorded as the phase's failure. */
internal class PhoneRulesRosterUnavailable : Exception("phone rules roster unavailable")

/**
 * The phone-rules phase. A phone with no rule entries reads no roster and runs the rules pass as before. With entries,
 * a readable roster first retires the revoked writers' unattempted commands (which also forgets their rule sets), then
 * the rules pass runs. An unreadable roster skips the rules pass: the phase fails, so the pass goes on without it.
 * [permitted] is the pass's own cancellation check. The roster is a network wait, so it is checked again after the
 * roster arrives and after retirement; a cancelled pass throws cancellation, never the unavailable record.
 */
internal fun phoneRulesPhase(
    hasEntries: () -> Boolean,
    roster: () -> RevokedRoster,
    retire: (List<String>) -> Unit,
    permitted: () -> Boolean = { true },
    rules: () -> Boolean,
): Boolean {
    if (!hasEntries()) return rules()
    val known = roster()
    ensurePermitted(permitted)
    return when (known) {
        is RevokedRoster.Checked -> {
            retireRevokedWriters(known.revokedIds, retire)
            ensurePermitted(permitted)
            rules()
        }
        RevokedRoster.Unavailable -> throw PhoneRulesRosterUnavailable()
    }
}

private fun ensurePermitted(permitted: () -> Boolean) {
    if (!permitted()) throw CancellationException("gateway pass cancelled")
}

/**
 * The phone-rules and dispatch revocation work of one gateway pass. It owns the pass's single roster read: the
 * phone-rules phase and the dispatch retirement share it, and neither outlives the pass.
 */
internal class PassRevocationWiring(
    private val client: NativeClientInterface,
    loadRoster: () -> RevokedRoster,
    private val permitted: () -> Boolean,
    private val nowMs: () -> Long,
) {
    private val roster = PassRevokedRoster(loadRoster)

    /**
     * The phone-rules phase. The entry check goes through the overview because no cheaper existence read is exported:
     * the overview builds views and runs bookkeeping, so the check is not free and runs once per LIVE pass.
     */
    fun phoneRules(rules: () -> Boolean): Boolean = phoneRulesPhase(
        hasEntries = { client.phoneRulesOverview(nowMs()).entries.isNotEmpty() },
        roster = roster::get,
        retire = { client.retireUnattemptedCommandsFromProducers(it) },
        permitted = permitted,
        rules = rules,
    )

    /** Dispatch's revoked-writer retirement, behaving as before for a roster that could not be read. */
    fun dispatchRetirement(listed: Boolean) {
        retireRevokedForDispatch(roster, listed, client, nowMs()) { client.retireUnattemptedCommandsFromProducers(it) }
    }
}

/** Runs the phone-rules pass and posts its notices. Asks for another pass only when it changed something and more remains. */
private fun runPhoneRules(context: Context, client: NativeClientInterface): Boolean {
    val nowMs = System.currentTimeMillis()
    val utcOffsetMinutes = TimeZone.getDefault().getOffset(nowMs) / 60_000
    return phoneRulesPass(
        run = { client.runPhoneRules(nowMs, utcOffsetMinutes) },
        notices = { client.takePhoneRulesNotices() },
        post = { PluginRulesNotifier.post(context, it.toPluginRulesNotice()) },
    )
}

/**
 * One phone-rules pass: the core pass, then its notices. A failing notice read ends this pass's notices (the phase
 * guard records it) without touching the rest of the gateway pass.
 */
internal fun phoneRulesPass(
    run: () -> NativePhoneRulesReport,
    notices: () -> List<NativePhoneRulesNotice>,
    post: (NativePhoneRulesNotice) -> Unit,
): Boolean {
    val report = run()
    postPhoneRulesNotices(notices(), post)
    return phoneRulesWantsAnotherPass(report)
}

internal fun phoneRulesWantsAnotherPass(report: NativePhoneRulesReport): Boolean = report.more && report.progressed

/** Posts each notice on its own: a notice that fails to post is recorded and never drops the rest. */
internal fun postPhoneRulesNotices(notices: List<NativePhoneRulesNotice>, post: (NativePhoneRulesNotice) -> Unit) {
    notices.forEach { notice ->
        try {
            post(notice)
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            recordPhoneRulesFailure(error)
        }
    }
}

private fun recordPhoneRulesFailure(error: Throwable) {
    if (!SyncDiagnostics.enabled) return
    SyncDiagnostics.record(
        SyncTraceEvent.GATEWAY_PHASE,
        SyncTraceField.PHASE to BackgroundDiagnostics.PHONE_RULES_PHASE,
        SyncTraceField.SUCCESS to 0,
        SyncTraceField.CORE_ERROR to gatewayErrorKind(error),
    )
}

private fun GatewaySyncWorker.gatewayDiagnosticMetadata(): GatewayWorkerDiagnostic {
    val data = inputData
    val sessionMatches = data.keyValueMap.containsKey(GatewayWork.DIAGNOSTIC_SESSION) &&
        data.getLong(GatewayWork.DIAGNOSTIC_SESSION, 0L) == SyncDiagnostics.currentSessionToken()
    val hasTimestamp = data.keyValueMap.containsKey(GatewayWork.DIAGNOSTIC_ENQUEUED_MS)
    return GatewayWorkerDiagnostic(
        parent = if (sessionMatches) data.getLong(GatewayWork.DIAGNOSTIC_PARENT, 0L) else 0L,
        requestTrace = if (sessionMatches) data.getLong(GatewayWork.DIAGNOSTIC_REQUEST_TRACE, 0L) else 0L,
        enqueuedMs = if (sessionMatches && hasTimestamp) data.getLong(GatewayWork.DIAGNOSTIC_ENQUEUED_MS, 0L) else null,
        unavailable = !sessionMatches || !hasTimestamp,
    )
}
