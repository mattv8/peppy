package dev.peppy.mobile.googlemessages

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import androidx.annotation.VisibleForTesting
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import dev.peppy.mobile.MainActivity
import dev.peppy.mobile.RcsReadWake
import dev.peppy.mobile.RcsSendWake
import dev.peppy.mobile.RemoteMessagingRuntime
import dev.peppy.mobile.R
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkCount
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.rcsReadSyncPermitted
import dev.peppy.mobile.telephony.SimRoutes
import java.util.concurrent.Executor
import java.util.concurrent.ExecutorService
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.ThreadFactory
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.peppy_mobile_bindings.NativeCarrierCommand
import uniffi.peppy_mobile_bindings.gatewayPendingNativeRcsCommands
import uniffi.peppy_mobile_bindings.gatewayPendingGroupCarrierRoute
import uniffi.peppy_mobile_bindings.gatewayPendingRcsMediaCommands
import uniffi.peppy_mobile_bindings.NativeClient
import dev.peppy.mobile.gateway.cachedProducerRetirement
import dev.peppy.mobile.gateway.revocationCheckedCandidates
import uniffi.peppy_mobile_bindings.rcsCanonicalizerRevision

private fun daemonFactory(name: String) = ThreadFactory { task -> Thread(task, name).apply { isDaemon = true } }

private fun idleTimeoutSingleThreadExecutor(name: String): ExecutorService =
    ThreadPoolExecutor(1, 1, 60L, TimeUnit.SECONDS, LinkedBlockingQueue(), daemonFactory(name)).apply {
        allowCoreThreadTimeOut(true)
    }

private fun idleTimeoutScheduledExecutor(name: String): ScheduledExecutorService =
    ScheduledThreadPoolExecutor(1, daemonFactory(name)).apply {
        setKeepAliveTime(60L, TimeUnit.SECONDS)
        allowCoreThreadTimeOut(true)
    }

internal val DEFAULT_NOTIFICATION_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-notification")
internal val DEFAULT_CLOSE_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-close")
internal val DEFAULT_RCS_RECEIVE_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-rcs-receive")
internal val DEFAULT_RCS_BOOTSTRAP_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-rcs-bootstrap")
internal val DEFAULT_RCS_ELIGIBILITY_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-rcs-eligibility")
internal val DEFAULT_TYPING_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-typing")

private data class ReceiveSweepRequest(
    val serviceGeneration: Long,
    val runGeneration: Long,
    val lease: LinkHandleLease,
    val cancelled: AtomicBoolean,
)

/** One receive run and the lease it runs on. Readiness proofs and their queued publishes compare this pair, never a bare number. */
private data class ReceiveRunToken(val lease: LinkHandleLease, val run: Long)

/** The group-member contribution of one status publish: the run it was sampled in, or null when that run ended and the sample is dropped. */
private class MemberSample(val token: ReceiveRunToken?)

/** A live record that arrived for a conversation with no mapping yet, kept for the targeted bootstrap that follows. */
internal data class LiveTriggerRecord(val sentAtMs: Long?, val recordJson: String, val leaseGeneration: Long? = null)

class GoogleMessagesLinkService : Service() {
    private val lock = Any()
    @Volatile private var foregroundUpdatesFenced = false
    private val backoff = RunBackoff()
    private var worker: Thread? = null
    private var workerLease: LinkHandleLease? = null
    private var leaseReservation = 0L
    private var requestedGeneration = 0L
    private var lifecycleGeneration = 0L
    private var lastStartId = 0
    @Volatile private var cancelled = false
    /** The run whose index read last proved support; guarded by [receiveSweepLock]. */
    private var groupMemberProof: ReceiveRunToken? = null
    private var lastNotification: String? = null
    private lateinit var nativeRcsSendWork: RcsNativeSendWork
    private val carrierProofWakes = CarrierProofWakeTracker()
    private val groupCarrierRouteBudget = GroupCarrierRouteBudget({ deps.elapsedRealtime() })
    private val carrierHandoffRequested = AtomicBoolean(false)
    private lateinit var mediaRcsSendWork: RcsNativeSendWork
    private lateinit var mediaRcsReceiveWork: RcsNativeSendWork
    private lateinit var reactionWork: RcsNativeSendWork
    private lateinit var readWork: RcsNativeSendWork
    private lateinit var readMarkerWork: RcsNativeSendWork
    /** Set by a link trigger and consumed by the next marker run; a gateway wake leaves it clear. */
    private val readLinkWake = AtomicBoolean(false)
    private lateinit var groupMemberChangeWork: RcsNativeSendWork
    private lateinit var groupNameChangeWork: RcsNativeSendWork
    private lateinit var mediaFiles: RcsMediaPrivateFiles
    private lateinit var mediaQueue: RcsMediaTransferQueue
    private lateinit var typingBridge: TypingBridge
    private lateinit var deps: LinkServiceDeps
    private var typingRetirementListener: (() -> Unit)? = null
    @Volatile private var typingStoppedForPeers = false
    private val runtimePeersListener: () -> Unit = { requestLiveTypingUpdate() }
    private var eligibilityPublisher: RcsEligibilityPublisher? = null
    private val eligibilityLock = Any()
    private var eligibilityDirty = false
    private var eligibilityScheduled = false
    private var bootstrapLease: LinkHandleLease? = null
    private var bootstrap: RcsLinkBootstrap? = null
    /** Newest live record per unmapped conversation, bounded by [MAX_LIVE_TRIGGERS]; guarded by [lock]. */
    private val liveTriggers = LinkedHashMap<String, LiveTriggerRecord>()
    private lateinit var targetedBootstrap: RcsTargetedBootstrapDrain
    @Volatile private var lastBootstrapAtMs: Long? = null
    private val readinessLock = Any()
    private var readinessScheduled = false
    private var readinessPending = false
    /** Trigger of the pass that is running or starts next. Read once when a pass starts. */
    private var readinessTrigger = READINESS_TRIGGER_OTHER
    /** Trigger of the first request that queued the rerun in [readinessPending]. */
    private var readinessQueuedTrigger = READINESS_TRIGGER_OTHER
    private val blockedSendRetry = BlockedSendRetry(
        schedule = { delayMs, task -> BLOCKED_SEND_RETRY_SCHEDULER.schedule(task, delayMs, TimeUnit.MILLISECONDS) },
        sendWaiting = ::nativeSendWaiting,
        retry = {
            if (isCurrent(lifecycleGeneration)) {
                recordGoogleMessagesLinkEvent("readiness", "retry_timer", 0L)
                requestRcsBootstrap(READINESS_TRIGGER_RETRY_TIMER)
            }
        },
    )
    private val groupBlockedSendRetry = BlockedSendRetry(
        schedule = { delayMs, task -> BLOCKED_SEND_RETRY_SCHEDULER.schedule(task, delayMs, TimeUnit.MILLISECONDS) },
        sendWaiting = ::nativeSendWaiting,
        retry = {
            if (isCurrent(lifecycleGeneration)) {
                recordGoogleMessagesLinkEvent("readiness", "retry_timer", 0L)
                requestRcsBootstrap(READINESS_TRIGGER_RETRY_TIMER)
            }
        },
    )
    private val receiveSweepLock = Any()
    private var receiveRunGeneration = 0L
    private var receiveRunLease: LinkHandleLease? = null
    private var pendingReceiveSweep: ReceiveSweepRequest? = null
    private var runningReceiveSweep: ReceiveSweepRequest? = null
    private var receiveSweepDrainScheduled = false
    private var networkCallbackRegistered = false
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            if (isCurrent(lifecycleGeneration)) mediaRcsReceiveWork.start()
        }
    }

    override fun onCreate() {
        super.onCreate()
        deps = linkServiceDeps(this)
        createNotificationChannel(this)
        // Created before this service becomes the active target, so targeted requests never see it uninitialized.
        targetedBootstrap = RcsTargetedBootstrapDrain(
            executor = CALLER_DRIVEN_BOOTSTRAP_EXECUTOR,
            alive = { isCurrent(lifecycleGeneration) },
            run = ::runTargetedBootstrap,
        )
        var retireText: () -> Boolean = { false }
        nativeRcsSendWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = {
                NativeGateway.open(applicationContext)
                    ?.let { client ->
                        val cached = cachedProducerRetirement(applicationContext, client)
                        retireText = cached
                        runPendingGroupCreates(client, cached)
                        val pending = client.pendingCommands()
                        val pendingIds = pending.map { it.commandId }.toSet()
                        carrierProofWakes.retainPendingCommands(pendingIds)
                        val candidates = revocationCheckedCandidates(
                            read = { gatewayPendingNativeRcsCommands(client) },
                            retire = cached,
                            client = client,
                            nowMs = deps.currentTimeMillis(),
                        ).map { RcsNativeCommand(it.commandId, it.conversationId, it.recipient) }
                        groupCarrierRouteBudget.retainPending(pendingIds)
                        val allCandidates = try {
                            val probes = deps.groupRouteListing { pendingGroupCarrierRouteForBatch(
                                client,
                                { pending.any { it.message.transport == "mms" && it.message.recipients.size >= 2 } },
                                { SimRoutes.current().singleOrNull()?.routeId },
                                deps.currentTimeMillis(),
                                ::gatewayPendingGroupCarrierRoute,
                            ) }
                            if (probes == null) candidates else appendGroupCarrierRouteProbe(
                                candidates, groupCarrierRouteBudget, probes,
                            ) { reason, count ->
                                if (reason == "group_unproven") recordGoogleMessagesLinkCount("send_pending", reason, count)
                                else recordGoogleMessagesLinkEvent("group_send", reason, 0L)
                            }
                        } catch (interrupted: InterruptedException) {
                            Thread.currentThread().interrupt()
                            throw interrupted
                        } catch (_: Exception) {
                            candidates
                        }
                        allCandidates.also { candidates ->
                            val code = when {
                                candidates.isNotEmpty() -> "candidates"
                                pending.isNotEmpty() -> "pending_without_candidates"
                                else -> "no_candidates"
                            }
                            recordGoogleMessagesLinkEvent("send_work", code, 0L)
                            recordPendingShapes(pending)
                        }
                    }
                    .orEmpty()
            },
            execute = { command -> retireText(); runNativeRcsSend(command) },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
            carrierHandoffRequested = { carrierHandoffRequested.getAndSet(false) },
        )
        mediaFiles = RcsMediaPrivateFiles(applicationContext).also { it.sweep() }
        mediaQueue = RcsMediaTransferQueue(NATIVE_RCS_MEDIA_EXECUTOR)
        var retireMedia: () -> Boolean = { false }
        mediaRcsSendWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = {
                NativeGateway.open(applicationContext)
                    ?.let { client ->
                        val cached = cachedProducerRetirement(applicationContext, client)
                        retireMedia = cached
                        runPendingGroupCreates(client, cached)
                        revocationCheckedCandidates(
                            read = { gatewayPendingRcsMediaCommands(client, deps.currentTimeMillis()) },
                            retire = cached,
                            client = client,
                            nowMs = deps.currentTimeMillis(),
                        )
                    }
                    .orEmpty()
                    .map { RcsNativeCommand(it.commandId, it.conversationId, it.recipient) }
            },
            execute = { command -> retireMedia(); runMediaRcsSend(command) },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        mediaRcsReceiveWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = {
                NativeGateway.open(applicationContext)?.gatewayPendingRcsMediaReceiveTasks().orEmpty()
                    .map { RcsNativeCommand(it.messageId, "", it.attachmentIndex.toString()) }
            },
            execute = { command -> runMediaRcsReceive(command.commandId, command.recipient.toUInt()) },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        reactionWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            // Like the sibling queues, the link is opened only when core holds work for it.
            candidates = {
                val generation = lifecycleGeneration
                if (!isCurrent(generation) || Thread.currentThread().isInterrupted) {
                    emptyList()
                } else {
                    val core = pinnedReactionCore()
                    val report = try {
                        core?.pendingJobsReport()
                    } catch (failure: Exception) {
                        if (failure is InterruptedException) Thread.currentThread().interrupt()
                        recordGoogleMessagesLinkEvent("reaction", "pending_failed", 0L)
                        null
                    }
                    if (report != null && report.settledResults > 0u) reactionSettledUploadPending.set(true)
                    if (report != null && report.jobs.isEmpty()) uploadPendingReactionRecovery(generation)
                    if (report == null || report.jobs.isEmpty()) emptyList() else listOf(REACTION_PASS)
                }
            },
            execute = { runReactionPass() },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        readWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            // The host gate runs before core is asked, because listing pending read effects retires expired rows.
            candidates = {
                rcsReadPassCandidates(
                    permitted = { rcsReadSyncPermitted(applicationContext) },
                    pending = { NativeGateway.open(applicationContext)?.pendingRcsReadEffects(deps.currentTimeMillis(), 1u).orEmpty() },
                    token = READ_PASS,
                )
            },
            execute = { runReadPass() },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        // One queued marker run per service; RcsNativeSendWork coalesces wakes that arrive while a run is active.
        readMarkerWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = { listOf(READ_MARKER_PASS) },
            execute = { runReadMarkers() },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        groupMemberChangeWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = {
                val pending = NativeGateway.open(applicationContext)?.pendingGroupMemberChangeJobs().orEmpty()
                // The process's first pass runs even with nothing listed: discovery may have settled an interrupted attempt.
                if (pending.isEmpty() && groupMemberFirstDrainRan) emptyList() else listOf(GROUP_MEMBER_PASS)
            },
            execute = { runGroupMemberChangePass() },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        groupNameChangeWork = RcsNativeSendWork(
            enabled = ::nativeRcsEnabled,
            candidates = { if (pinnedGroupNameCore()?.pendingJobs().isNullOrEmpty()) emptyList() else listOf(GROUP_NAME_PASS) },
            execute = { runGroupNameChangePass() },
            current = { isCurrent(lifecycleGeneration) },
            executor = NATIVE_RCS_SEND_EXECUTOR,
        )
        typingBridge = deps.typingBridgeFactory(applicationContext)
        TypingReceiveSinkRegistry.sink = typingBridge
        lifecycleGeneration = replaceActive(this)
        RemoteMessagingRuntime.peersListener = runtimePeersListener
        (getSystemService(ConnectivityManager::class.java))?.let {
            it.registerDefaultNetworkCallback(networkCallback)
            networkCallbackRegistered = true
        }
        typingRetirementListener = NativeGateway.addRetirementListener {
            typingBridge.stop()
            invalidateBootstrapUnresolvedCache()
        }
        LinkCoreBridge.scheduleOwnerUnlinkCutover(applicationContext)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Foreground promotion must not wait behind a stale notification refresh.
        publishStatusNow(LinkStatus(0, "pairing", false, false, false, 0, ""), lifecycleGeneration)
        synchronized(lock) {
            lastStartId = startId
            requestedGeneration += 1
            if (worker == null || worker?.isAlive != true) startWorkerLocked(requestedGeneration)
        }
        nativeRcsSendWork.start()
        reactionWork.start()
        groupMemberChangeWork.start()
        groupNameChangeWork.start()
        // Lease-free and independent of the cancellable rename worker: an interrupted rename settles even if teardown races.
        if (nativeRcsEnabled()) {
            NATIVE_RCS_SEND_EXECUTOR.execute {
                runCatching {
                    val core = pinnedGroupNameCore() ?: return@execute
                    settleInterruptedGroupNameChangesOnStartup(core, groupNameUploadLatch, ::requestGroupNameResultUpload)
                }
            }
        }
        mediaRcsSendWork.start()
        mediaRcsReceiveWork.start()
        readWork.start()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        // Fence in-flight work before teardown cleanup runs and before cancelWorker() detaches the handle.
        synchronized(lock) {
            cancelled = true
            liveTriggers.clear()
        }
        typingRetirementListener?.invoke()
        typingRetirementListener = null
        typingBridge.stop()
        typingStoppedForPeers = false
        if (TypingReceiveSinkRegistry.sink === typingBridge) TypingReceiveSinkRegistry.sink = null
        if (RemoteMessagingRuntime.peersListener === runtimePeersListener) RemoteMessagingRuntime.peersListener = null
        blockedSendRetry.stop()
        groupBlockedSendRetry.stop()
        nativeRcsSendWork.stop()
        reactionWork.stop()
        readWork.stop()
        readMarkerWork.stop()
        groupMemberChangeWork.stop()
        groupNameChangeWork.stop()
        mediaRcsSendWork.stop()
        mediaRcsReceiveWork.stop()
        mediaQueue.stop()
        if (networkCallbackRegistered) {
            getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(networkCallback)
            networkCallbackRegistered = false
        }
        RcsMediaReceiveCoordinator.clearCapacityCache()
        mediaFiles.sweep()
        cancelWorker()
        clearActive(this)
        publishTerminalReactionUnsupported(lifecycleGeneration)
        publishTerminalGroupMemberChangeUnsupported(lifecycleGeneration)
        publishTerminalGroupNameChangeUnsupported(lifecycleGeneration)
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    /** Records bounded, content-free command shapes without loading thread history. */
    private fun recordPendingShapes(pending: List<NativeCarrierCommand>) {
        if (!SyncDiagnostics.enabled) return
        pending.take(MAX_PENDING_SHAPE_DIAGNOSTICS).forEach { command ->
            val message = command.message
            val shape = when {
                message.attachmentIds.isNotEmpty() -> "attachments"
                message.transport != "sms" -> "not_sms"
                message.recipients.size != 1 -> "recipients"
                else -> "single_sms_text"
            }
            recordGoogleMessagesLinkEvent("send_pending", shape, 0L)
        }
    }

    private fun runNativeRcsSend(command: RcsNativeCommand) {
        if (command.carrierRouteSubscriptionId != null) {
            runGroupCarrierRoute(
                command, groupCarrierRouteBudget,
                { executeNativeRcsSend(command) ?: RcsNativeSendOutcome.REFUSED },
                {
                    groupBlockedSendRetry.progressed()
                    carrierHandoffRequested.set(true)
                    GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.RCS_SEND)
                },
                { groupBlockedSendRetry.refused() },
            )
            return
        }
        val outcome = executeNativeRcsSend(command) ?: return
        when (carrierProofWakes.record(command.commandId, outcome)) {
            CarrierProofWakeAction.WAKE -> {
                carrierHandoffRequested.set(true)
                GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.RCS_SEND)
            }
            CarrierProofWakeAction.PROOF_WINDOW_MISSED ->
                recordGoogleMessagesLinkEvent("direct_send", "proof_window_missed", 0L)
            CarrierProofWakeAction.NONE -> Unit
        }
        if (outcome == RcsNativeSendOutcome.SUBMITTED || outcome == RcsNativeSendOutcome.OUTCOME_UNKNOWN) {
            GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.RCS_SEND)
        }
        // A carrier handoff has not sent anything yet and ends the batch, so later commands
        // still wait: keep one retry armed, as for a refusal.
        when (outcome) {
            RcsNativeSendOutcome.REFUSED, RcsNativeSendOutcome.CARRIER_ONLY -> blockedSendRetry.refused()
            // A phone rule hold waits: it neither arms the retry nor counts as progress.
            RcsNativeSendOutcome.HELD -> Unit
            else -> blockedSendRetry.progressed()
        }
        publishNativeRcsEligibility(command.conversationId)
    }

    private fun executeNativeRcsSend(command: RcsNativeCommand): RcsNativeSendOutcome? = deps.nativeSendExecution(command) {
        val lease = LinkRuntime.handleLease(this) ?: run {
            recordGoogleMessagesLinkEvent("send_work", "lease_unavailable", 0L)
            return@nativeSendExecution null
        }
        val clock = RcsNativeClock(System::currentTimeMillis)
        RcsNativeSendCoordinator(
            RcsNativeGoAdapter(lease),
            RcsNativeCoreAdapter(applicationContext, clock),
            RcsNativeAndroidRouteReader(applicationContext, clock),
            clock,
            rcsCanonicalizerRevision().toInt(),
            RcsNativeAndroidRouteChangeRevoker(applicationContext),
            onRefusalRecorded = { GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.RCS_REFUSAL) },
            hasActiveReceiveLane = { googleId -> NativeGateway.open(applicationContext)?.gatewayRcsReceiveContext(googleId) != null },
            onReceiveLaneReopened = ::offerTargetedBootstrap,
        ).execute(command)
    }

    private fun runMediaRcsSend(command: RcsNativeCommand) {
        val lease = LinkRuntime.handleLease(this) ?: return
        val now = deps.currentTimeMillis
        dispatchLinkMediaSend(
            applicationContext, lease, command, { mediaFiles }, { mediaQueue }, now,
            sendAttachment = { mediaCommand, index, onRefusalRecorded ->
                runNativeRcsSend(mediaCommand, index, onRefusalRecorded)
            },
            sendCaption = { captionCommand, onRefusalRecorded ->
                runNativeRcsMediaCaptionSend(captionCommand, onRefusalRecorded)
            },
            restart = { mediaRcsSendWork.start() },
        )
    }

    private fun runMediaRcsReceive(messageId: String, attachmentIndex: UInt) {
        val lease = LinkRuntime.handleLease(this) ?: return
        val client = NativeGateway.open(applicationContext) ?: return
        val task = client.gatewayPendingRcsMediaReceiveTasks()
            .firstOrNull { it.messageId == messageId && it.attachmentIndex == attachmentIndex } ?: return
        RcsMediaReceiveCoordinator(
            applicationContext, mediaFiles, mediaQueue, client, lease,
            { isCurrent(lifecycleGeneration) },
            { mediaRcsReceiveWork.start() },
        ).submit(task)
    }

    private fun runNativeRcsSend(command: RcsNativeCommand, attachmentIndex: UInt, onRefusalRecorded: () -> Unit = {}): RcsNativeSendOutcome {
        val lease = LinkRuntime.handleLease(this) ?: return RcsNativeSendOutcome.REFUSED
        val clock = RcsNativeClock(deps.currentTimeMillis)
        val outcome = RcsNativeSendCoordinator(
            RcsNativeGoAdapter(lease), RcsNativeCoreAdapter(applicationContext, clock, attachmentIndex),
            RcsNativeAndroidRouteReader(applicationContext, clock), clock, rcsCanonicalizerRevision().toInt(),
            RcsNativeAndroidRouteChangeRevoker(applicationContext), onRefusalRecorded,
            hasActiveReceiveLane = { googleId -> NativeGateway.open(applicationContext)?.gatewayRcsReceiveContext(googleId) != null },
            onReceiveLaneReopened = ::offerTargetedBootstrap,
        ).execute(command)
        publishNativeRcsEligibility(command.conversationId)
        return outcome
    }

    private fun runNativeRcsMediaCaptionSend(command: RcsNativeCommand, onRefusalRecorded: () -> Unit = {}): RcsNativeSendOutcome {
        val lease = LinkRuntime.handleLease(this) ?: return RcsNativeSendOutcome.REFUSED
        val clock = RcsNativeClock(deps.currentTimeMillis)
        val outcome = RcsNativeSendCoordinator(
            RcsNativeGoAdapter(lease), RcsNativeCoreAdapter(applicationContext, clock, mediaCaption = true),
            RcsNativeAndroidRouteReader(applicationContext, clock), clock, rcsCanonicalizerRevision().toInt(),
            RcsNativeAndroidRouteChangeRevoker(applicationContext), onRefusalRecorded,
            hasActiveReceiveLane = { googleId -> NativeGateway.open(applicationContext)?.gatewayRcsReceiveContext(googleId) != null },
            onReceiveLaneReopened = ::offerTargetedBootstrap,
        ).execute(command)
        publishNativeRcsEligibility(command.conversationId)
        return outcome
    }

    private fun publishNativeRcsEligibility(conversationId: String) {
        if (!nativeRcsEnabled()) return
        runCatching {
            val client = NativeGateway.open(applicationContext) ?: return
            val publisher = eligibilityPublisher ?: RcsEligibilityPublisher(
                deps.eligibilityPortFactory(client),
                current = { isCurrent(lifecycleGeneration) },
            ).also { eligibilityPublisher = it }
            publisher.publish(listOf(conversationId))
        }.onFailure { recordGoogleMessagesLinkEvent("link", "rcs_eligibility_failed", 0) }
    }

    private fun publishNativeRcsEligibility() {
        if (!nativeRcsEnabled()) return
        runCatching {
            val client = NativeGateway.open(applicationContext) ?: return
            val publisher = eligibilityPublisher ?: RcsEligibilityPublisher(
                deps.eligibilityPortFactory(client),
                current = { isCurrent(lifecycleGeneration) },
            ).also { eligibilityPublisher = it }
            publisher.publish(client.gatewayRcsLinkOwnedConversations().map { it.conversationId })
        }.onFailure { recordGoogleMessagesLinkEvent("link", "rcs_eligibility_failed", 0) }
    }

    /** Conversation callbacks coalesce to one background eligibility publication without a timer or poll. */
    private fun queueNativeRcsEligibility() {
        if (!nativeRcsEnabled()) return
        val schedule = synchronized(eligibilityLock) {
            eligibilityDirty = true
            if (eligibilityScheduled) false else {
                eligibilityScheduled = true
                true
            }
        }
        if (!schedule) return
        try {
            deps.eligibilityExecutor.execute(::drainNativeRcsEligibility)
        } catch (_: RuntimeException) {
            synchronized(eligibilityLock) { eligibilityScheduled = false }
            recordGoogleMessagesLinkEvent("link", "rcs_eligibility_failed", 0)
        }
    }

    private fun drainNativeRcsEligibility() {
        while (true) {
            val publish = synchronized(eligibilityLock) {
                if (!eligibilityDirty) {
                    eligibilityScheduled = false
                    return
                }
                eligibilityDirty = false
                true
            }
            if (publish) publishNativeRcsEligibility()
        }
    }

    /** Coalesces readiness work; only full ownership bootstrap observes the five-minute throttle. */
    private fun requestRcsBootstrap(trigger: Long = READINESS_TRIGGER_OTHER) {
        recordGoogleMessagesLinkEvent("readiness", "requested", 0L)
        targetedBootstrap.kick()
        val schedule = synchronized(readinessLock) {
            if (readinessScheduled) {
                if (!readinessPending && SyncDiagnostics.enabled) readinessQueuedTrigger = trigger
                readinessPending = true
                false
            } else {
                readinessScheduled = true
                if (SyncDiagnostics.enabled) readinessTrigger = trigger
                true
            }
        }
        if (!schedule) return
        try {
            deps.bootstrapExecutor.execute(::drainRcsReadiness)
        } catch (_: RuntimeException) {
            synchronized(readinessLock) { readinessScheduled = false }
            recordGoogleMessagesLinkEvent("link", "rcs_bootstrap_failed", 0)
            blockedSendRetry.stillBlocked()
        }
    }

    private fun drainRcsReadiness() {
        while (true) {
            runCatching(::runRcsReadinessPass).onFailure {
                recordGoogleMessagesLinkEvent("link", "rcs_bootstrap_failed", 0)
                blockedSendRetry.stillBlocked()
            }
            val rerun = synchronized(readinessLock) {
                if (readinessPending) {
                    readinessPending = false
                    if (SyncDiagnostics.enabled) readinessTrigger = readinessQueuedTrigger
                    true
                } else {
                    readinessScheduled = false
                    false
                }
            }
            if (!rerun) return
        }
    }

    /**
     * Whether any command still waits. It reads the pending ledger, never the native candidate page, which
     * advances a cursor. A closed gateway has nothing to retry; a failed read keeps the send blocked.
     */
    private fun nativeSendWaiting(): Boolean = runCatching {
        NativeGateway.open(applicationContext)?.pendingCommands()?.isNotEmpty() ?: false
    }.getOrDefault(true)

    private fun runRcsReadinessPass() {
        // The receive run this pass starts in: its support proof counts only while that run is still the active one.
        val readinessRun = activeRunToken()
        // The receive run is captured above under its lock. The diagnostics tap is allocated only while diagnostics are on.
        val indexTap = if (SyncDiagnostics.enabled) IndexOutcomeTap() else null
        val trigger = if (indexTap != null) synchronized(readinessLock) { readinessTrigger } else READINESS_TRIGGER_OTHER
        val startedAt = if (indexTap != null) deps.elapsedRealtime() else 0L
        var success = false
        try {
            val generation = lifecycleGeneration
            val bootstrap = currentBootstrap(generation) ?: run {
                recordGoogleMessagesLinkEvent("readiness", "bootstrap_unavailable", 0L)
                blockedSendRetry.stillBlocked()
                return
            }
            // Every pass reads the fence marker before its scan; zero (nothing releasable) writes nothing. A releasable
            // fence changes the scan once per process: the first such pass refreshes in full, and later passes use
            // ensure. Only an explicit ingested scanned result releases a fence.
            val readinessLease = bootstrapLease
            val scan = groupMemberReadinessPolicy.scan(
                groupMemberChangeCore(),
                onMarkerRead = ::tripGroupMemberUploadLatch,
                fullScan = { scanAndIngestRcsGroups(readinessLease, LinkHandle::refreshConversationIndex, indexTap) },
                ensure = { scanAndIngestRcsGroups(readinessLease, LinkHandle::ensureConversationIndex, indexTap) },
                wakeSends = ::wakeNativeRcsSends,
            )
            if (!scan.indexReady) {
                blockedSendRetry.stillBlocked()
                return
            }
            if (readinessLease != null) markGroupMemberChangesReady(readinessRun, generation)
            nativeRcsSendWork.start()
            reactionWork.start()
            groupMemberChangeWork.start()
            groupNameChangeWork.start()
            mediaRcsSendWork.start()
            mediaRcsReceiveWork.start()
            readWork.start()
            val now = deps.currentTimeMillis()
            val lastBootstrap = lastBootstrapAtMs
            if ((lastBootstrap == null || now - lastBootstrap >= FULL_BOOTSTRAP_INTERVAL_MS) && bootstrap.run() != RcsBootstrapResult.STOPPED) {
                lastBootstrapAtMs = now
            }
            targetedBootstrap.drainNow()
            success = true
            sweepOwnedConversations(generation)
        } finally {
            if (indexTap != null) BackgroundDiagnostics.linkReadiness(trigger, indexTap.outcome, deps.elapsedRealtime() - startedAt, success)
        }
    }

    private fun offerTargetedBootstrap(googleConversationId: String) {
        targetedBootstrap.offer(googleConversationId)
        requestRcsBootstrap()
    }

    /** Keeps the newest record per conversation, evicting the oldest conversation past [MAX_LIVE_TRIGGERS], then offers the bootstrap. */
    internal fun offerLiveTrigger(googleConversationId: String, sentAtMs: Long?, recordJson: String, leaseGeneration: Long? = null) {
        synchronized(lock) {
            val currentGeneration = maxOf(workerLease?.generation ?: 0L, bootstrapLease?.generation ?: 0L).takeIf { it > 0L }
            if (leaseGeneration != null && currentGeneration != null && leaseGeneration < currentGeneration) return
            val effectiveGeneration = leaseGeneration ?: workerLease?.generation
            val existing = liveTriggers[googleConversationId]
            val newGeneration = effectiveGeneration ?: Long.MIN_VALUE
            val oldGeneration = existing?.leaseGeneration ?: Long.MIN_VALUE
            val keepNew = existing == null || newGeneration > oldGeneration ||
                (newGeneration == oldGeneration && (sentAtMs ?: Long.MIN_VALUE) >= (existing.sentAtMs ?: Long.MIN_VALUE))
            if (keepNew) {
                liveTriggers.remove(googleConversationId)
                while (liveTriggers.size >= MAX_LIVE_TRIGGERS) {
                    val oldest = liveTriggers.keys.firstOrNull() ?: break
                    liveTriggers.remove(oldest)
                }
                liveTriggers[googleConversationId] = LiveTriggerRecord(sentAtMs, recordJson, effectiveGeneration)
            }
        }
        offerTargetedBootstrap(googleConversationId)
    }

    internal fun peekLiveTrigger(googleConversationId: String, leaseGeneration: Long? = null): LiveTriggerRecord? =
        synchronized(lock) { liveTriggers[googleConversationId]?.takeIf { leaseGeneration == null || it.leaseGeneration == null || it.leaseGeneration == leaseGeneration } }

    /** Removes the trigger only when it is still [consumed], so a newer arrival during the bootstrap survives. */
    internal fun clearLiveTrigger(googleConversationId: String, consumed: LiveTriggerRecord) {
        synchronized(lock) {
            if (liveTriggers[googleConversationId] === consumed) liveTriggers.remove(googleConversationId)
        }
    }

    /**
     * Ingests the current complete candidate snapshot into core so groups link, pause, withdraw, or create.
     * Reads only the link handle and the gateway client; no lease is held across the Go call.
     */
    private fun reconcileRcsGroups(lease: LinkHandleLease?): Boolean = reconcileRcsGroupsToken(lease) != null

    /** The ingested snapshot's token, or null when no complete snapshot reached core. */
    private fun reconcileRcsGroupsToken(lease: LinkHandleLease?): String? {
        val handle = lease?.handle ?: return null
        val client = NativeGateway.open(applicationContext) ?: return null
        val snapshot = runCatching { handle.conversationCandidateSnapshot() }.getOrNull() ?: return null
        return RcsGroupReconciler(NativeRcsGroupIngestPort(client), RcsWallClock).reconcileToken(snapshot)
    }

    /**
     * One index refresh or ensure, then the candidate snapshot ingest. The token is set only when this call scanned
     * the index and its snapshot was ingested, the only proof that releases group-member fences.
     */
    private fun scanAndIngestRcsGroups(lease: LinkHandleLease?, request: (LinkHandle) -> String, tap: IndexOutcomeTap? = null): RcsGroupScan {
        val response = conversationIndexResponse(lease, request, tap) ?: return RcsGroupScan(indexReady = false, ingested = false, snapshotToken = null)
        val token = reconcileRcsGroupsToken(lease)
        val scanned = indexScanProvesSnapshot(response)
        return RcsGroupScan(indexReady = true, ingested = token != null, snapshotToken = token?.takeIf { scanned && it.isNotEmpty() })
    }

    private fun groupMemberChangeCore() = RcsGroupMemberChangeCoreAdapter { NativeGateway.open(applicationContext) }

    /**
     * Wakes held sends through the core's send listener, which starts the native text send work and the media send
     * work (and the receive work only when commands progressed). Used after a fence release and after a not-done attempt.
     */
    private fun wakeNativeRcsSends() = RcsSendWake.notifyCommandsJournaled(false)

    /** Receive-side hook: a fresh group snapshot for an unknown sender or an unmapped group record. */
    private fun reconcileRcsGroupsFromLease(): Boolean {
        if (!nativeRcsEnabled()) return false
        val lease = synchronized(lock) { workerLease } ?: LinkRuntime.handleLease(this)
        return reconcileRcsGroups(lease)
    }

    /**
     * Carrier-pending group texts whose create is needed. Core decides with its own rules; a non-create answer
     * skips the permit, so this changes no state unless core issues one.
     */
    private fun runPendingGroupCreates(client: NativeClient, retire: () -> Boolean) {
        if (!nativeRcsEnabled()) return
        val groupCommands = revocationCheckedCandidates(
            read = {
                runCatching { client.pendingCommands() }.getOrDefault(emptyList()).filter {
                    it.message.transport == "mms" && it.message.recipients.size >= 2
                }
            },
            retire = retire,
            client = client,
            nowMs = deps.currentTimeMillis(),
        )
        // The link handle is opened only when a group text is actually waiting.
        if (groupCommands.isEmpty()) return
        val lease = LinkRuntime.handleLease(this) ?: return
        val creates = RcsGroupCreateCoordinator(
            core = NativeRcsGroupCreateCore(client),
            createRcsGroup = { request -> LinkRuntime.withCapturedLinkOperation(lease) { it.createRcsGroup(request) } },
            // A fresh index, never the snapshot cached before the create, so a just-created group can be seen.
            reconcile = {
                runFenceReleasingScan(
                    groupMemberChangeCore(),
                    { scanAndIngestRcsGroups(lease, LinkHandle::refreshConversationIndex) },
                    ::wakeNativeRcsSends,
                    onMarkerRead = ::tripGroupMemberUploadLatch,
                ).ingested
            },
            clock = RcsWallClock,
        )
        groupCommands.forEach {
            retire()
            creates.create(it.message.conversationId, it.commandId)
        }
    }

    /** Runs one keyed target on the bootstrap executor. Lease or generation loss stops the drain pass. */
    private fun runTargetedBootstrap(googleConversationId: String): RcsBootstrapResult {
        val bootstrap = currentBootstrap(lifecycleGeneration) ?: return RcsBootstrapResult.STOPPED
        return bootstrap.run(googleConversationId)
    }

    /** Refresh is serialized by the bootstrap executor; a pending-event refusal gets one retry, never a loop. */
    /** A readiness pass needs a usable index, not a new one: a rescan refuses sends while it runs. */
    /** Diagnostic-only: the readiness record's index outcome, kept only while diagnostics record a pass. */
    private class IndexOutcomeTap {
        var outcome = INDEX_OUTCOME_UNKNOWN
    }

    /** The usable index response, or null when no usable index was reached. */
    private fun conversationIndexResponse(lease: LinkHandleLease?, request: (LinkHandle) -> String, tap: IndexOutcomeTap? = null): String? {
        val activeLease = lease ?: run {
            tap?.outcome = INDEX_OUTCOME_FAILED
            return null
        }
        val handle = activeLease.handle
        val refresh = {
            runCatching { request(handle) }.getOrDefault("{\"code\":\"unavailable\"}").also { response ->
                val reason = when {
                    response.contains("\"code\":\"ok\"") -> "refresh_ok"
                    response.contains("pending") -> "refresh_pending"
                    else -> "refresh_other"
                }
                recordGoogleMessagesLinkEvent("readiness", reason, 0L)
                if (response.contains("\"code\":\"ok\"") && !response.contains("\"index\":\"reused\"") &&
                    !response.contains("\"index\":\"adopted\"")) {
                    deps.invalidateSweepMemo(activeLease)
                }
                if (tap != null) tap.outcome = indexOutcomeOf(response)
            }
        }
        val first = refresh()
        if (first.contains("\"code\":\"ok\"")) return first
        if (!first.contains("pending")) return null
        return refresh().takeIf { it.contains("\"code\":\"ok\"") }
    }

    private fun indexOutcomeOf(response: String): Long = when {
        !response.contains("\"code\":\"ok\"") -> INDEX_OUTCOME_FAILED
        response.contains("\"index\":\"reused\"") -> INDEX_OUTCOME_REUSED
        response.contains("\"index\":\"adopted\"") -> INDEX_OUTCOME_ADOPTED
        else -> INDEX_OUTCOME_SCANNED
    }

    private fun sweepOwnedConversations(generation: Long) {
        if (!nativeRcsEnabled()) return
        if (!isCurrent(generation)) return
        requestReceiveSweepAfterReady()
    }

    /** The bootstrap is reused per lease so its candidate continuation survives between runs. */
    private fun currentBootstrap(generation: Long): RcsLinkBootstrap? {
        if (!isCurrent(generation) || !nativeRcsEnabled()) return null
        val lease = synchronized(lock) { workerLease } ?: LinkRuntime.handleLease(this) ?: return null
        return synchronized(lock) {
            if (bootstrapLease !== lease) {
                bootstrapLease = lease
                liveTriggers.entries.removeIf { it.value.leaseGeneration?.let { gen -> gen < lease.generation } == true }
                bootstrap = deps.bootstrapFactory(applicationContext, lease) {
                    isCurrent(generation) && LinkRuntime.ownsObservationLease(lease)
                }
            }
            checkNotNull(bootstrap)
        }
    }

    private fun invalidateBootstrapUnresolvedCache() {
        synchronized(lock) { bootstrap }?.invalidateUnresolvedCache()
    }

    private fun startWorkerLocked(generation: Long) {
        cancelled = false
        worker = Thread { runWorker(generation) }.also { it.start() }
    }

    private fun runWorker(generation: Long) {
        try {
            waitForLinkedRun()
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        } finally {
            synchronized(lock) {
                if (!cancelled && active === this) {
                    if (generation != requestedGeneration) {
                        startWorkerLocked(requestedGeneration)
                    } else {
                        worker = null
                        stopSelf(lastStartId)
                    }
                }
            }
        }
    }

    private fun waitForLinkedRun() {
        val waitStartedAt = deps.elapsedRealtime()
        val lease = acquireWorkerLease() ?: return
        val handle = lease.handle
        while (isCurrent(lifecycleGeneration)) {
            val token = LinkCoreBridge.observationToken()
            val status = runCatching { LinkStatus.parse(handle.status()) }.getOrElse { return }
            if (!LinkCoreBridge.recordObservation(token, lease, applicationContext, status)) return
            publishStatus(status)
            when (nextServiceAction(status, LinkRuntime.pairingInProgress.get(), status.running)) {
                ServiceAction.STOP -> {
                    publishAttentionIfNeeded(status)
                    return
                }
                ServiceAction.WAIT -> {
                    if (deps.elapsedRealtime() - waitStartedAt >= MAX_PAIRING_WAIT_MS) return
                    if (!sleepInterruptibly(PAIRING_WAIT_MS)) return
                }
                ServiceAction.RUN -> return runWithRetry(lease)
            }
        }
    }

    private fun acquireWorkerLease(): LinkHandleLease? {
        val reservation = synchronized(lock) {
            if (cancelled || active !== this) return null
            ++leaseReservation
        }
        if (!LinkCoreBridge.recordPreStart(applicationContext)) return null
        val lease = LinkRuntime.handleLease(this) ?: return null
        return synchronized(lock) {
            if (cancelled || active !== this || leaseReservation != reservation) null
            else lease.also { workerLease = it }
        }
    }

    private fun beginReceiveRun(lease: LinkHandleLease): Long = synchronized(receiveSweepLock) {
        receiveRunGeneration += 1
        receiveRunLease = lease
        pendingReceiveSweep?.cancelled?.set(true)
        pendingReceiveSweep = null
        runningReceiveSweep?.cancelled?.set(true)
        receiveRunGeneration
    }

    private fun finishReceiveRun(lease: LinkHandleLease, runGeneration: Long) = synchronized(receiveSweepLock) {
        if (receiveRunGeneration != runGeneration || receiveRunLease != lease) return@synchronized
        pendingReceiveSweep?.cancelled?.set(true)
        pendingReceiveSweep = null
        runningReceiveSweep?.cancelled?.set(true)
        receiveRunLease = null
    }

    private fun requestReceiveSweepAfterReady() {
        if (!nativeRcsEnabled()) return
        val schedule = synchronized(receiveSweepLock) {
            val lease = receiveRunLease ?: return@synchronized false
            if (!isCurrent(lifecycleGeneration) || !LinkRuntime.ownsObservationLease(lease)) return@synchronized false
            pendingReceiveSweep?.cancelled?.set(true)
            runningReceiveSweep?.cancelled?.set(true)
            pendingReceiveSweep = ReceiveSweepRequest(
                lifecycleGeneration,
                receiveRunGeneration,
                lease,
                AtomicBoolean(false),
            )
            if (receiveSweepDrainScheduled) false else {
                receiveSweepDrainScheduled = true
                true
            }
        }
        if (!schedule) return
        try {
            deps.receiveSweepExecutor.execute(::drainReceiveSweeps)
        } catch (_: RuntimeException) {
            synchronized(receiveSweepLock) {
                pendingReceiveSweep?.cancelled?.set(true)
                pendingReceiveSweep = null
                receiveSweepDrainScheduled = false
            }
            recordGoogleMessagesLinkEvent("link", "rcs_receive_sweep_failed", 0)
        }
    }

    private fun drainReceiveSweeps() {
        while (true) {
            val request = synchronized(receiveSweepLock) {
                val next = pendingReceiveSweep
                if (next == null) {
                    runningReceiveSweep = null
                    receiveSweepDrainScheduled = false
                    return
                }
                pendingReceiveSweep = null
                runningReceiveSweep = next
                next
            }
            if (receiveSweepCurrent(request)) {
                runCatching { deps.receiveSweep(request.lease, request.cancelled) }
                    .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_receive_sweep_failed", 0) }
                // Reactions run after receive so facts from this sweep are ingested before requests act on them.
                reactionWork.start()
                groupMemberChangeWork.start()
                groupNameChangeWork.start()
                readWork.start()
            }
            synchronized(receiveSweepLock) {
                if (runningReceiveSweep === request) runningReceiveSweep = null
            }
        }
    }

    private fun receiveSweepCurrent(request: ReceiveSweepRequest): Boolean {
        if (request.cancelled.get() || !isCurrent(request.serviceGeneration)) return false
        if (!LinkRuntime.ownsObservationLease(request.lease)) return false
        return synchronized(receiveSweepLock) {
            !request.cancelled.get() &&
                receiveRunGeneration == request.runGeneration &&
                receiveRunLease == request.lease &&
                runningReceiveSweep === request
        }
    }

    private fun runWithRetry(lease: LinkHandleLease) {
        val handle = lease.handle
        while (isCurrent(lifecycleGeneration)) {
            val beforeRunToken = LinkCoreBridge.observationToken()
            val beforeRun = runCatching { LinkStatus.parse(handle.status()) }.getOrElse { return }
            if (!LinkCoreBridge.recordObservation(beforeRunToken, lease, applicationContext, beforeRun)) return
            if (beforeRun.state != "linked") return
            requestLiveTypingUpdate(beforeRun)
            publishStatus(beforeRun)
            val runGeneration = beginReceiveRun(lease)
            val failure = runCatching { handle.run() }.exceptionOrNull()
            finishReceiveRun(lease, runGeneration)
            if (filterReasonCode(failure?.message) == "event_overflow") {
                LinkRuntimeEventSink.record("link", "event_overflow", 0)
            }
            if (!isCurrent(lifecycleGeneration) || filterReasonCode(failure?.message) in STOP_CODES) return
            val afterRunToken = LinkCoreBridge.observationToken()
            val afterRun = runCatching { LinkStatus.parse(handle.status()) }.getOrElse { return }
            if (!LinkCoreBridge.recordObservation(afterRunToken, lease, applicationContext, afterRun)) return
            publishStatus(afterRun)
            if (afterRun.state != "linked") {
                requestLiveTypingUpdate(afterRun)
                publishAttentionIfNeeded(afterRun)
                return
            }
            if (failure == null || !sleepInterruptibly(backoff.nextDelayMillis())) return
        }
    }

    private fun sleepInterruptibly(delayMs: Long): Boolean = try {
        deps.sleeper(delayMs)
        !cancelled
    } catch (_: InterruptedException) {
        false
    }

    private fun cancelWorker() {
        if (::typingBridge.isInitialized) typingBridge.stop()
        cancelled = true
        synchronized(lock) { liveTriggers.clear() }
        synchronized(receiveSweepLock) {
            receiveRunGeneration += 1
            receiveRunLease = null
            pendingReceiveSweep?.cancelled?.set(true)
            pendingReceiveSweep = null
            runningReceiveSweep?.cancelled?.set(true)
        }
        val captured = synchronized(lock) {
            leaseReservation += 1
            worker?.interrupt()
            workerLease?.also { workerLease = null }
        }
        captured?.let { lease ->
            LinkRuntime.detachHandleForServiceStop(lease)?.let { handle ->
                deps.closeExecutor.execute { LinkRuntime.closeDetachedHandle(handle) }
            }
        }
    }

    /**
     * Waits a bounded time for the current worker to exit. Returns true when there was no worker, or when the
     * worker is no longer alive after the wait; false means it was still running when the bounded wait ended.
     */
    @VisibleForTesting internal fun joinWorker(): Boolean {
        val current = synchronized(lock) { worker } ?: return true
        if (current !== Thread.currentThread()) runCatching { current.join(SERVICE_STOP_JOIN_MS) }
        return !current.isAlive
    }

    private fun refreshNotificationAfterEvent() {
        val generation = lifecycleGeneration
        deps.notificationExecutor.execute {
            runCatching {
                if (!isCurrent(generation)) return@runCatching
                // The run is captured before the status is sampled, so the sample is attributable to that run only.
                val sampledIn = activeRunToken()
                val lease = synchronized(lock) { workerLease }
                    ?: LinkRuntime.handleLease(this)
                    ?: return@runCatching
                val handle = lease.handle
                val token = LinkCoreBridge.observationToken()
                val status = LinkStatus.parse(handle.status())
                if (!LinkCoreBridge.recordObservation(token, lease, applicationContext, status)) return@runCatching
                if (!isCurrent(generation)) return@runCatching
                publishStatusAndCapability(status, generation, memberSample(sampledIn, handle))
            }.onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
        }
    }

    /** Persists the observed status before callbacks query lifecycle-gated core state. */
    private fun recordCurrentLifecycleAfterEvent(): Boolean = runCatching {
        val lease = synchronized(lock) { workerLease }
            ?: LinkRuntime.handleLease(this)
            ?: return false
        val status = LinkStatus.parse(lease.handle.status())
        LinkCoreBridge.recordObservation(LinkCoreBridge.observationToken(), lease, applicationContext, status)
    }.getOrDefault(false)

    private fun publishStatus(status: LinkStatus) {
        val generation = lifecycleGeneration
        // Captured at enqueue: the task publishes for the run the status was taken in, whatever run is active when it runs.
        val member = MemberSample(activeRunToken())
        deps.notificationExecutor.execute {
            publishStatusAndCapability(status, generation, member)
        }
    }

    /**
     * The group-member contribution of a status sampled in [sampledIn] from [handle]: kept while that run is still the
     * active one; a sample taken outside any run stays a false only if no run began since. Anything else is dropped.
     */
    private fun memberSample(sampledIn: ReceiveRunToken?, handle: LinkHandle): MemberSample? = synchronized(receiveSweepLock) {
        when {
            sampledIn == null -> if (activeRunToken() == null) MemberSample(null) else null
            sampledIn.lease.handle !== handle -> null
            isActiveRunLocked(sampledIn) -> MemberSample(sampledIn)
            else -> null
        }
    }

    private fun publishStatusAndCapability(status: LinkStatus, generation: Long, member: MemberSample?) {
        publishStatusNow(status, generation)
        publishReactionCapability(status, generation)
        // A null sample drops only the group-member contribution; the other consumers of this status ran above.
        member?.let {
            publishGroupMemberChangeCapability(status, generation, it.token)
            publishGroupNameChangeCapability(status, generation, it.token)
        }
    }

    /** The receive run in progress as a token, or null when none is: the run's lease is present exactly while the run is live. */
    private fun activeRunToken(): ReceiveRunToken? = synchronized(receiveSweepLock) {
        receiveRunLease?.let { ReceiveRunToken(it, receiveRunGeneration) }
    }

    /** Whether [token] names the receive run in progress. The caller holds [receiveSweepLock]. */
    private fun isActiveRunLocked(token: ReceiveRunToken): Boolean =
        receiveRunLease != null && token.lease === receiveRunLease && token.run == receiveRunGeneration

    /** Whether the proof recorded for [token]'s run is [token] itself, and that run is still active. The caller holds [receiveSweepLock]. */
    private fun readyLocked(token: ReceiveRunToken): Boolean {
        if (!isActiveRunLocked(token)) return false
        val proof = groupMemberProof ?: return false
        return proof.lease === token.lease && proof.run == token.run
    }

    /**
     * Records the support proof of the run a readiness pass started in, and queues its publish. A pass records only
     * while its own run is active; the queued publish checks the same condition again when it runs.
     */
    private fun markGroupMemberChangesReady(token: ReceiveRunToken?, generation: Long) {
        if (token == null) return
        val recorded = synchronized(receiveSweepLock) {
            isActiveRunLocked(token).also { if (it) groupMemberProof = token }
        }
        if (!recorded) return
        val status = runCatching { LinkStatus.parse(token.lease.handle.status()) }.getOrNull() ?: return
        deps.notificationExecutor.execute { publishReadyCapability(token, status, generation) }
    }

    /** Publishes support from a readiness proof only while that proof's own run is still active; otherwise nothing, since the run-end path owns false. */
    private fun publishReadyCapability(token: ReceiveRunToken, status: LinkStatus, generation: Long) {
        if (!isCurrent(generation)) return
        val ready = synchronized(receiveSweepLock) { readyLocked(token) }
        if (!ready) return
        val realEngine = realEngineAvailable()
        if (groupMemberChangesSupported(status, realEngine, ready = true)) deliverGroupMemberCapability(true)
        if (groupNameChangesSupported(status, realEngine, ready = true)) deliverGroupNameChangeCapability(true)
    }

    /**
     * Advertises member changes on a status publish, using the run the status was taken in. A status taken outside any
     * run publishes its false. A status of the run still active publishes that run's decision. A status of a run that
     * has ended publishes nothing.
     */
    private fun publishGroupMemberChangeCapability(status: LinkStatus, generation: Long, token: ReceiveRunToken?) {
        if (!isCurrent(generation)) return
        val decision = synchronized(receiveSweepLock) {
            when {
                token == null -> false
                !isActiveRunLocked(token) -> null
                else -> groupMemberChangesSupported(status, realEngineAvailable(), readyLocked(token))
            }
        }
        decision?.let(::deliverGroupMemberCapability)
    }

    /** Member changes need the engine that opens the handle to be the real one: the same runtime seam the link itself uses. */
    private fun realEngineAvailable(): Boolean = linkRuntimeDeps(applicationContext).engine().available

    private fun deliverGroupMemberCapability(supported: Boolean) {
        runCatching { deps.publishGroupMemberChangeCapability(applicationContext, supported) }
            .onSuccess { published ->
                if (!published) return@onSuccess
                val changed = synchronized(activeLock) {
                    (lastPublishedGroupMemberChangeSupport != supported).also { lastPublishedGroupMemberChangeSupport = supported }
                }
                if (changed) runCatching { deps.wakeGatewayForGroupMemberChangeCapability(applicationContext) }
            }
            .onFailure { recordGoogleMessagesLinkEvent("group_member", "capability_failed", 0) }
    }

    private fun publishTerminalGroupMemberChangeUnsupported(generation: Long) {
        deps.notificationExecutor.execute {
            // An unknown value is a fresh process: core may still hold true from the previous one, so it counts as possibly true.
            val shouldPublish = synchronized(activeLock) {
                serviceGeneration == generation && lastPublishedGroupMemberChangeSupport != false
            }
            if (shouldPublish) deliverGroupMemberCapability(false)
        }
    }

    /** Advertises group renames from a status sample of the run in [token]; the same run rules as member changes. */
    private fun publishGroupNameChangeCapability(status: LinkStatus, generation: Long, token: ReceiveRunToken?) {
        if (!isCurrent(generation)) return
        val decision = synchronized(receiveSweepLock) {
            when {
                token == null -> false
                !isActiveRunLocked(token) -> null
                else -> groupNameChangesSupported(status, realEngineAvailable(), readyLocked(token))
            }
        }
        decision?.let(::deliverGroupNameChangeCapability)
    }

    private fun deliverGroupNameChangeCapability(supported: Boolean) {
        runCatching { deps.publishGroupNameChangeCapability(applicationContext, supported) }
            .onSuccess { published ->
                if (!published) return@onSuccess
                val changed = synchronized(activeLock) {
                    (lastPublishedGroupNameChangeSupport != supported).also { lastPublishedGroupNameChangeSupport = supported }
                }
                if (changed) runCatching { deps.wakeGatewayForGroupNameChangeCapability(applicationContext) }
            }
            .onFailure { recordGoogleMessagesLinkEvent("group_name", "capability_failed", 0) }
    }

    private fun publishTerminalGroupNameChangeUnsupported(generation: Long) {
        deps.notificationExecutor.execute {
            // An unknown value is a fresh process: core may still hold true from the previous one, so it counts as possibly true.
            val shouldPublish = synchronized(activeLock) {
                serviceGeneration == generation && lastPublishedGroupNameChangeSupport != false
            }
            if (shouldPublish) deliverGroupNameChangeCapability(false)
        }
    }

    /** The rename core over the gateway client a pass pins; discovery, startup settlement and the rename pass all use it. */
    private fun pinnedGroupNameCore(): RcsGroupNameChangeCore? = deps.groupNameChangeCore { NativeGateway.open(applicationContext) }

    /**
     * One serialized pass over pending renames, off the main thread. The drain settles interrupted attempts first and
     * then runs under a captured lease. Startup settlement runs separately, without a lease, in onStartCommand.
     */
    private fun runGroupNameChangePass() {
        val generation = lifecycleGeneration
        // Pinned for the whole pass: settlement, discovery and records all use the gateway client that issued the permit.
        val core = pinnedGroupNameCore() ?: return
        val lease = LinkRuntime.handleLease(this) ?: return
        RcsGroupNameChangeCoordinator(
            go = RcsGroupNameChangeGoAdapter(lease),
            core = core,
            // The cached candidate snapshot only: a rename fences no send, so no full index scan runs here.
            reconcileSnapshot = { reconcileRcsGroups(lease) },
            requestUpload = ::requestGroupNameResultUpload,
            uploadLatch = groupNameUploadLatch,
            // A stopped service (or a replaced lifecycle) begins no further rename; a running attempt still records.
            shouldContinue = { isCurrent(generation) },
        ).drain()
    }

    /** Results and refusals wait for the gateway upload; this only asks for one, under its own cause. */
    private fun requestGroupNameResultUpload() {
        runCatching { GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.RCS_GROUP_NAME_RESULT) }
    }

    /** One serialized pass over pending member changes, off the main thread. */
    private fun runGroupMemberChangePass() {
        val lease = LinkRuntime.handleLease(this) ?: return
        val generation = lifecycleGeneration
        // Pinned for the whole pass: settlement and its fence calls use the gateway client that issued the permit.
        val core = pinnedGroupMemberChangeCore { NativeGateway.open(applicationContext) } ?: return
        RcsGroupMemberChangeCoordinator(
            go = RcsGroupMemberChangeGoAdapter(lease),
            core = core,
            scan = { scanAndIngestRcsGroups(lease, LinkHandle::refreshConversationIndex) },
            wakeSends = ::wakeNativeRcsSends,
            requestUpload = ::requestGroupMemberResultUpload,
            uploadLatch = groupMemberUploadLatch,
            // A stopped service (or a replaced lifecycle) begins no further attempt; a running attempt still records.
            shouldContinue = { isCurrent(generation) },
        ).drain().let { settled -> if (settled) groupMemberFirstDrainRan = true }
    }

    /** The first refresh-marker read of the process also asks for the one-per-process upload. */
    private fun tripGroupMemberUploadLatch() = groupMemberUploadLatch.trip(::requestGroupMemberResultUpload)

    /** Results and refusals wait for the gateway upload; this only asks for one, under its own cause. */
    private fun requestGroupMemberResultUpload() {
        runCatching { GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.RCS_GROUP_MEMBER_RESULT) }
    }

    /**
     * Advertises reactions on every status publish. Core skips an unchanged value per key epoch, so a
     * new epoch is advertised without a local cache. Runs off the main thread.
     */
    private fun publishReactionCapability(status: LinkStatus, generation: Long) {
        if (!isCurrent(generation)) return
        val supported = reactionsSupported(status)
        runCatching { deps.publishReactionCapability(applicationContext, supported) }
            .onSuccess { published ->
                if (!published) return@onSuccess
                val changed = synchronized(activeLock) {
                    (lastPublishedReactionSupport != supported).also { lastPublishedReactionSupport = supported }
                }
                if (changed) {
                    runCatching { deps.wakeGatewayForReactionCapability(applicationContext) }
                }
            }
            .onFailure { recordGoogleMessagesLinkEvent("reaction", "capability_failed", 0) }
    }

    private fun publishTerminalReactionUnsupported(generation: Long) {
        deps.notificationExecutor.execute {
            // Same rule as the group-member terminal: an unknown value may be a persisted true from a previous process.
            val shouldPublish = synchronized(activeLock) {
                serviceGeneration == generation && lastPublishedReactionSupport != false
            }
            if (!shouldPublish) return@execute
            runCatching { deps.publishReactionCapability(applicationContext, false) }
                .onSuccess { published ->
                    if (!published) return@onSuccess
                    val changed = synchronized(activeLock) {
                        (lastPublishedReactionSupport != false).also { lastPublishedReactionSupport = false }
                    }
                    if (changed) {
                        runCatching { deps.wakeGatewayForReactionCapability(applicationContext) }
                    }
                }
                .onFailure { recordGoogleMessagesLinkEvent("reaction", "capability_failed", 0) }
        }
    }

    private fun pinnedReactionCore(): RcsReactionCore? = deps.reactionCore { NativeGateway.open(applicationContext) }

    private fun requestReactionResultUpload() {
        runCatching { deps.wakeGatewayForReactionResult(applicationContext) }
    }

    private fun uploadPendingReactionRecovery(generation: Long) {
        if (!isCurrent(generation) || Thread.currentThread().isInterrupted) return
        val settled = reactionSettledUploadPending.getAndSet(false)
        val recovery = reactionUploadLatch.claim()
        if (settled || recovery) requestReactionResultUpload()
    }

    /** One serialized pass over pending reaction jobs, off the main thread. */
    private fun runReactionPass() {
        val generation = lifecycleGeneration
        if (!isCurrent(generation) || Thread.currentThread().isInterrupted) return
        val core = pinnedReactionCore() ?: return
        val lease = LinkRuntime.handleLease(this) ?: run {
            uploadPendingReactionRecovery(generation)
            return
        }
        val shouldContinue = { isCurrent(generation) }
        RcsReactionCoordinator(
            go = RcsReactionGoAdapter(lease, shouldContinue),
            core = core,
            requestUpload = ::requestReactionResultUpload,
            uploadLatch = reactionUploadLatch,
            settledUploadPending = reactionSettledUploadPending,
            shouldContinue = shouldContinue,
        ).drain()
    }

    /** One serialized pass over pending RCS read effects, off the main thread. */
    private fun runReadPass() {
        val lease = LinkRuntime.handleLease(this) ?: return
        RcsReadCoordinator(RcsReadGoAdapter(lease), RcsReadCoreAdapter(NativeGateway.open(applicationContext)), { rcsReadSyncPermitted(applicationContext) }).drain()
    }

    /**
     * One inbound marker sweep on the send executor. The lease is captured once per run, and the queue fences a torn-down
     * service before this runs; the coordinator rechecks the lease before each apply and confirm.
     */
    private fun runReadMarkers() {
        val linkEvent = readLinkWake.getAndSet(false)
        if (!isCurrent(lifecycleGeneration) || !rcsReadSyncPermitted(applicationContext)) {
            // A torn-down service or a closed gate clears the flag, so unrelated gateway passes stop waking it.
            readSweepPending = false
            return
        }
        val lease = LinkRuntime.handleLease(this)
        RcsReadMarkerCoordinator(
            go = RcsReadMarkerGoAdapter(lease),
            core = RcsReadMarkerCoreAdapter(NativeGateway.open(applicationContext)),
            permitted = { rcsReadSyncPermitted(applicationContext) },
            current = { isCurrent(lifecycleGeneration) && lease != null && LinkRuntime.ownsObservationLease(lease) },
            enqueueGatewayPass = { GatewayWork.enqueueAfterCapture(applicationContext, GatewayEnqueueCause.RCS_READ) },
            initialSweepPending = readSweepPending,
            publishSweep = { readSweepPending = it },
            triggeredByLinkEvent = linkEvent,
        ).run()
    }

    /** A link trigger marks its wake, so the run it leads to can give core one sweep step even with no Go page. */
    private fun requestReadMarkersFromLink() {
        readLinkWake.set(true)
        readMarkerWork.start()
    }

    private fun publishStatusNow(status: LinkStatus, generation: Long) {
        synchronized(activeLock) {
            if (!isCurrent(generation) || foregroundUpdatesFenced) return
            val key = "${status.state}:${status.running}:${status.phoneResponding}"
            if (lastNotification == key) return
            lastNotification = key
            if (!isCurrent(generation) || foregroundUpdatesFenced) return
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(status), foregroundServiceType())
        }
    }

    private fun publishAttentionIfNeeded(status: LinkStatus) {
        if (status.state !in ATTENTION_STATES) return
        val generation = lifecycleGeneration
        foregroundUpdatesFenced = true
        synchronized(activeLock) {
            if (!isCurrent(generation)) return
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_DETACH)
            if (!isCurrent(generation)) return
            postAttentionNotification(status)
        }
    }

    private fun isCurrent(generation: Long): Boolean =
        !cancelled && active === this && lifecycleGeneration == generation && serviceGeneration == generation

    @VisibleForTesting internal fun isLifecycleCurrentForTest(): Boolean = isCurrent(lifecycleGeneration)

    /** Reads Go state before the gateway session, so no core mutex is held across a Go call. */
    private fun requestLiveTypingUpdate(status: LinkStatus? = null) {
        if (!nativeRcsEnabled()) return
        val generation = lifecycleGeneration
        deps.typingExecutor.execute {
            if (!isCurrent(generation)) return@execute
            val current = status ?: LinkRuntime.handleLease(this)?.let { lease ->
                runCatching { LinkStatus.parse(lease.handle.status()) }.getOrNull()
            }
            if (!isCurrent(generation)) return@execute
            if (current?.state != "linked" || !current.running) {
                typingBridge.stop()
                return@execute
            }
            val credentials = deps.typingSession(applicationContext)
            val peers = deps.peersPresent()
            if (!isCurrent(generation)) return@execute
            when {
                credentials == null -> typingBridge.stop()
                peers == false -> if (!typingStoppedForPeers) {
                    typingStoppedForPeers = true
                    typingBridge.stop()
                }
                else -> {
                    typingStoppedForPeers = false
                    typingBridge.start(credentials)
                }
            }
        }
    }

    private fun notification(status: LinkStatus, attention: Boolean = false): Notification {
        val text = when {
            attention -> getString(R.string.peppy_google_messages_link_notif_text_attention)
            status.state == "pairing" -> getString(R.string.peppy_google_messages_link_notif_text_pairing)
            status.running && status.phoneResponding -> getString(R.string.peppy_google_messages_link_notif_text_connected)
            status.running -> getString(R.string.peppy_google_messages_link_notif_text_phone_not_responding)
            else -> getString(R.string.peppy_google_messages_link_notif_text_reconnecting)
        }
        return NotificationCompat.Builder(this, CHANNEL_ID).setSmallIcon(R.drawable.peppy_logo)
            .setContentTitle(getString(R.string.peppy_google_messages_link_notif_title)).setContentText(text)
            .setContentIntent(PendingIntent.getActivity(this, NOTIFICATION_ID, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
            .setCategory(NotificationCompat.CATEGORY_SERVICE).setVisibility(NotificationCompat.VISIBILITY_SECRET)
            .setOnlyAlertOnce(true).setShowWhen(false).setOngoing(!attention).setAutoCancel(attention).build()
    }

    private fun foregroundServiceType(): Int = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING else 0

    private fun postAttentionNotification(status: LinkStatus) {
        if (!canPostNotifications(this)) return
        try {
            NotificationManagerCompat.from(this).notify(NOTIFICATION_ID, notification(status, attention = true))
        } catch (_: SecurityException) {
            // The owner can revoke notification permission after the check.
        }
    }

    companion object {
        internal const val CHANNEL_ID = "google_messages_link"
        internal const val NOTIFICATION_ID = 4110
        private const val PAIRING_WAIT_MS = 200L
        private const val FULL_BOOTSTRAP_INTERVAL_MS = 5 * 60 * 1000L
        private const val MAX_PENDING_SHAPE_DIAGNOSTICS = 8
        private const val MAX_LIVE_TRIGGERS = 64
        private const val MAX_PAIRING_WAIT_MS = 30_000L + 30_000L + 300_000L + 30_000L
        private val STOP_CODES = setOf("link_closed", "unlink_in_progress", "pair_cancelled", "run_refused")
        private val ATTENTION_STATES = setOf("needs_relink", "signed_out")
        @Volatile private var active: GoogleMessagesLinkService? = null
        @Volatile private var serviceGeneration = 0L
        private val activeLock = Any()
        private var lastPublishedReactionSupport: Boolean? = null
        private var lastPublishedGroupMemberChangeSupport: Boolean? = null
        private var lastPublishedGroupNameChangeSupport: Boolean? = null
        private val groupMemberUploadLatch = GroupMemberUploadLatch()
        private val groupMemberReadinessPolicy = FenceReadinessPolicy()
        @Volatile private var groupMemberFirstDrainRan = false
        private val groupNameUploadLatch = GroupNameUploadLatch()
        private val reactionUploadLatch = ReactionUploadLatch()
        private val reactionSettledUploadPending = AtomicBoolean(false)
        internal fun resetReactionUploadLatchForTest() {
            reactionUploadLatch.resetForTest()
            reactionSettledUploadPending.set(false)
        }
        /** Memory only: a sweep that core or Go still has work for. Read by [RcsReadWake.sweepPending]. */
        @Volatile private var readSweepPending = false
        internal fun resetReactionSupportForTest() = synchronized(activeLock) { lastPublishedReactionSupport = null }
        /** Test seam: a fresh process has published nothing, so the group-member cache is unknown. */
        internal fun resetGroupMemberSupportForTest() = synchronized(activeLock) { lastPublishedGroupMemberChangeSupport = null }
        /** Test seam: a fresh process has published nothing, so the group-rename cache is unknown. */
        internal fun resetGroupNameChangeSupportForTest() = synchronized(activeLock) { lastPublishedGroupNameChangeSupport = null }
        @Volatile internal var nativeRcsSendExecutorEnabledForTest: Boolean? = null
        internal fun nativeRcsEnabled(): Boolean = nativeRcsSendExecutorEnabledForTest ?: NATIVE_RCS_ENABLED
        /** The phone can execute reaction jobs only while native RCS is on and the link is running. */
        internal fun reactionsSupported(status: LinkStatus): Boolean =
            nativeRcsEnabled() && status.state == "linked" && status.running

        /**
         * Member changes need the real engine, the reaction conditions, and [ready]: a successful index read on the
         * current lease. Groups verification is not in the status JSON; the Go prepare refuses without it.
         */
        internal fun groupMemberChangesSupported(status: LinkStatus, realEngine: Boolean, ready: Boolean): Boolean =
            realEngine && ready && nativeRcsEnabled() && status.state == "linked" && status.running

        /** Group renames share the member-change gate: the real engine, this run's index proof, and a linked, running link. */
        internal fun groupNameChangesSupported(status: LinkStatus, realEngine: Boolean, ready: Boolean): Boolean =
            groupMemberChangesSupported(status, realEngine, ready)

        fun createNotificationChannel(context: Context) {
            context.getSystemService(NotificationManager::class.java).createNotificationChannel(NotificationChannel(CHANNEL_ID, context.getString(R.string.peppy_google_messages_link_notif_channel_name), NotificationManager.IMPORTANCE_LOW).apply {
                description = context.getString(R.string.peppy_google_messages_link_notif_channel_desc)
                setShowBadge(false)
                lockscreenVisibility = Notification.VISIBILITY_SECRET
            })
        }
        fun start(context: Context) { try { ContextCompat.startForegroundService(context, Intent(context, GoogleMessagesLinkService::class.java)) } catch (_: IllegalStateException) {} catch (_: SecurityException) {} }
        fun stop(context: Context) { stopAndAwait(context); cancelAttention(context) }
        fun stopAndAwait(context: Context) { active?.let { it.cancelWorker(); it.joinWorker() }; context.stopService(Intent(context, GoogleMessagesLinkService::class.java)) }
        internal fun stopActiveWorker() { active?.cancelWorker() }
        internal fun requestTargetedRcsBootstrap(googleConversationId: String) {
            active?.offerTargetedBootstrap(googleConversationId)
        }
        internal fun requestTargetedRcsBootstrapWithRecord(googleConversationId: String, sentAtMs: Long?, recordJson: String, leaseGeneration: Long? = null) {
            active?.offerLiveTrigger(googleConversationId, sentAtMs, recordJson, leaseGeneration)
        }
        internal fun peekLiveTrigger(googleId: String, leaseGeneration: Long? = null): LiveTriggerRecord? = active?.peekLiveTrigger(googleId, leaseGeneration)
        internal fun clearLiveTrigger(googleId: String, consumed: LiveTriggerRecord) {
            active?.clearLiveTrigger(googleId, consumed)
        }
        internal fun requestRcsGroupReconcile(): Boolean = active?.reconcileRcsGroupsFromLease() ?: false
        fun cancelAttention(context: Context) { NotificationManagerCompat.from(context).cancel(NOTIFICATION_ID) }
        internal fun onLinkEvent(kind: String, code: String) {
            if (kind == "native_prepare" || kind == "conversation_refresh" || kind == "conversation_scan" || kind == "conversation_rpc") return
            active?.let { service ->
                runCatching {
                    val connectionReady = kind == "conn" && code in setOf("ready", "recovered")
                    val indexStale = kind == "index" && code == "stale"
                    val publishesEligibility = connectionReady || indexStale || (kind == "conversation" && code == "updated")
                    val lifecycleRecorded = !publishesEligibility || service.recordCurrentLifecycleAfterEvent()
                    if (publishesEligibility && !lifecycleRecorded) recordGoogleMessagesLinkEvent("readiness", "lifecycle_refused", 0L)
                    if (connectionReady) {
                        service.backoff.reset()
                        service.requestReadMarkersFromLink()
                    }
                    service.requestLiveTypingUpdate()
                    if (publishesEligibility && lifecycleRecorded) {
                        service.requestRcsBootstrap(READINESS_TRIGGER_LINK_EVENT)
                        if (connectionReady) service.publishNativeRcsEligibility()
                        else service.queueNativeRcsEligibility()
                    }
                    service.refreshNotificationAfterEvent()
                }.onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
            }
        }
        /** A `read/markers` event starts only the inbound sweep. It skips the readiness, typing and change-signal work of [onLinkEvent]. */
        internal fun onReadMarkersEvent() {
            runCatching { active?.requestReadMarkersFromLink() }
                .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
        }
        /** Test seam: sets the memory-only sweep flag that [RcsReadWake.sweepPending] reports. */
        internal fun setReadSweepPendingForTest(value: Boolean) {
            readSweepPending = value
        }
        internal fun registerSendWake() {
            RcsReadWake.listener = {
                runCatching {
                    active?.readWork?.start()
                    if (RcsReadWake.sweepPending()) active?.readMarkerWork?.start()
                }
                    .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
            }
            RcsReadWake.sweepPending = { readSweepPending }
            RcsReadWake.permitted = { active?.let { rcsReadSyncPermitted(it.applicationContext) } ?: false }
            RcsSendWake.proofBlockedListener = { ids ->
                runCatching { active?.groupCarrierRouteBudget?.proofBlocked(ids) }
                    .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
            }
            RcsSendWake.localCaptureListener = {
                runCatching { active?.invalidateBootstrapUnresolvedCache() }
                    .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
            }
            RcsSendWake.listener = { commandsProgressed ->
                runCatching {
                    recordGoogleMessagesLinkEvent("send_work", "wake", 0L)
                    active?.nativeRcsSendWork?.start()
                    active?.mediaRcsSendWork?.start()
                    if (commandsProgressed) {
                        active?.invalidateBootstrapUnresolvedCache()
                        active?.mediaRcsReceiveWork?.start()
                        active?.reactionWork?.start()
                        active?.groupMemberChangeWork?.start()
                        active?.groupNameChangeWork?.start()
                    }
                }
                    .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
            }
        }
        internal fun requestRcsMediaReceive() {
            runCatching { active?.mediaRcsReceiveWork?.start() }
                .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0) }
        }
        private fun replaceActive(service: GoogleMessagesLinkService): Long = synchronized(activeLock) {
            active?.cancelWorker()
            serviceGeneration += 1
            active = service
            serviceGeneration
        }
        private fun clearActive(service: GoogleMessagesLinkService) = synchronized(activeLock) {
            if (active === service) active = null
        }
        private fun canPostNotifications(context: Context): Boolean =
            (Build.VERSION.SDK_INT < 33 || ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) &&
                NotificationManagerCompat.from(context).areNotificationsEnabled()
        private const val SERVICE_STOP_JOIN_MS = 2_000L
        private const val NATIVE_RCS_ENABLED = true
        private const val READINESS_TRIGGER_LINK_EVENT = 1L
        private const val READINESS_TRIGGER_RETRY_TIMER = 2L
        private const val READINESS_TRIGGER_OTHER = 3L
        private const val INDEX_OUTCOME_UNKNOWN = 0L
        private const val INDEX_OUTCOME_REUSED = 1L
        private const val INDEX_OUTCOME_ADOPTED = 2L
        private const val INDEX_OUTCOME_SCANNED = 3L
        private const val INDEX_OUTCOME_FAILED = 4L
        private val REACTION_PASS = RcsNativeCommand("reactions", "", "")
        private val GROUP_MEMBER_PASS = RcsNativeCommand("group_members", "", "")
        private val GROUP_NAME_PASS = RcsNativeCommand("group_names", "", "")
        private val READ_PASS = RcsNativeCommand("rcs_reads", "", "")
        private val READ_MARKER_PASS = RcsNativeCommand("read_markers", "", "")
        private val NATIVE_RCS_SEND_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-rcs-send")
        // Readiness calls drainNow; offer and kick only arm keys in this service.
        private val CALLER_DRIVEN_BOOTSTRAP_EXECUTOR = Executor { }
        private val BLOCKED_SEND_RETRY_SCHEDULER = idleTimeoutScheduledExecutor("peppy-rcs-retry")
        /** Never run Go media I/O on a gmlink callback thread. Shared with future receive transfers. */
        private val NATIVE_RCS_MEDIA_EXECUTOR = idleTimeoutSingleThreadExecutor("peppy-rcs-media")
    }
}
