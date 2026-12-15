package dev.peppy.mobile

import android.Manifest
import android.os.SystemClock
import androidx.work.WorkManager
import kotlinx.coroutines.CancellationException
import dev.peppy.mobile.account.isAccountPolicyDenial
import dev.peppy.mobile.attachments.AttachmentRetentionDriver
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.gateway.GatewayHttp
import dev.peppy.mobile.gateway.GatewayStateStore
import dev.peppy.mobile.gateway.GatewayTransportException
import dev.peppy.mobile.gateway.HistoryTooLargeKind
import dev.peppy.mobile.gateway.HttpResult
import dev.peppy.mobile.gateway.RecoveryReason
import dev.peppy.mobile.gateway.SyncPhase
import dev.peppy.mobile.mms.MMS_ACCOUNT_PAUSED_REASON
import dev.peppy.mobile.mms.MmsTransferResult
import dev.peppy.mobile.sms.DispatchSummary
import dev.peppy.mobile.telephony.SimRoutes
import java.io.IOException
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeIngestState
import uniffi.peppy_mobile_bindings.NativeRawSnapshotRecord
import uniffi.peppy_mobile_bindings.NativeSnapshotManifestEntry
import uniffi.peppy_mobile_bindings.NativeSnapshotProgress
import uniffi.peppy_mobile_bindings.NativeSnapshotPurpose

/** Server rejected the credential; retrying cannot help until the user re-imports. */
class GatewayAuthException : IOException("credential rejected")

/**
 * A coded `operation_not_permitted` 403: the account is read-only. It pauses the phase that hit it
 * for this pass. It is never an auth failure, an outbox rejection, or a soft rejection.
 */
internal class GatewayAccountPausedException : IOException("account access paused")
internal class StaleGatewaySessionException : IllegalStateException("gateway session retired")

/**
 * One bounded sync pass over authenticated HTTP. Phases are isolated: a receive or snapshot failure
 * does not prevent uploading captures, and vice versa; the first transient failure is reported so
 * the worker retries with backoff.
 *
 * Bootstrap: a fresh database never starts live replay at cursor 0 (which would deliver historical
 * commands as live). It stages the server snapshot first (the core imports those commands as
 * historical, so they can never obtain a carrier permit). Any snapshot record produced by this
 * device ID proves the credential was used by an earlier install: the gateway enters the durable
 * RECOVERY_REQUIRED state, sets the core restore guard, and never uploads or touches the carrier.
 * Nothing is uploaded and no command is executed until the bootstrap snapshot is fully drained.
 *
 * Budgets per pass: snapshot staging and snapshot draining each have a 20-second time budget; live
 * replay has up to 4 pages (200 events) and 4 apply batches of 50; uploads have up to 50 entries
 * before and after dispatch, and carrier dispatch handles at most 10 commands.
 */
class GatewaySync internal constructor(
    private val transport: SyncTransport,
    private val effects: SyncEffectRunners,
    private val callbacks: SyncCallbacks,
) {
    /** Flat constructor kept for existing callers; it groups the parameters into the transport, effect, and callback bundles. */
    constructor(
        client: NativeClientInterface,
        http: GatewayHttp,
        state: GatewayStateStore,
        deviceId: String,
        dispatch: () -> DispatchSummary,
        capabilities: JSONObject,
        media: () -> MmsTransferResult = { MmsTransferResult(false, 0, 0, emptyList()) },
        /** Owner contact pass (capture, scan, permitted OS writes); true when bounded work remains. */
        contacts: () -> Boolean = { false },
        /** Contact photo reference registration/reclaim; must precede outbox upload. */
        contactPhotos: () -> Boolean = { false },
        /** Android-only bounded cleanup after finalized outbox work. */
        cleanupMmsCiphertext: () -> Unit = {},
        /** Bounded archive/blocklist reconciliation with the companion messaging app. */
        messagingApp: () -> Unit = {},
        /** Phone rules pass (message rules, send settlement, notices); true only when it changed something and more remains. */
        phoneRules: () -> Boolean = { false },
        /** Fences transport completions from a vault/device binding replaced while the pass was active. */
        sessionCurrent: () -> Boolean = { true },
        /** Atomically validates the session and applies a short preference-only commit. */
        commitSessionState: (() -> Unit) -> Boolean = { commit -> commit(); true },
        /** Reconciles durable cancellation requests after receive/apply and before effects. */
        processPendingSendCancellations: () -> Boolean = { client.processPendingSendCancellations() },
        /** Publishes this phone's dismissal availability; the production caller supplies the OS facts. */
        publishNotificationDismissalStatus: () -> Unit = {},
        /** Applies core-owned dismissals through the notification listener, which may be disconnected. */
        notificationDismissals: () -> Unit = { NotificationMirrorService.runPendingDismissals() },
        /**
         * Retires commands a snapshot swallowed as history, at most one core batch per LIVE pass before
         * dispatch. Returns true while the core reports more to retire, so the pass asks for another pass.
         */
        retireSwallowedCommands: () -> Boolean = {
            client.retireSwallowedCommands()
            client.swallowedRetirementMoreRemains()
        },
        /** Cancellation fences phases before they admit new permits or invoke host effects. */
        effectPermitted: () -> Boolean = { true },
        nowMs: () -> Long = { System.currentTimeMillis() },
        /** Monotonic clock for snapshot pass budgets. */
        elapsedMs: () -> Long = { SystemClock.elapsedRealtime() },
    ) : this(
        transport = SyncTransport(client = client, http = http, state = state, deviceId = deviceId, capabilities = capabilities),
        effects = SyncEffectRunners(
            dispatch = dispatch,
            media = media,
            contacts = contacts,
            contactPhotos = contactPhotos,
            cleanupMmsCiphertext = cleanupMmsCiphertext,
            messagingApp = messagingApp,
            phoneRules = phoneRules,
            processPendingSendCancellations = processPendingSendCancellations,
            publishNotificationDismissalStatus = publishNotificationDismissalStatus,
            notificationDismissals = notificationDismissals,
            retireSwallowedCommands = retireSwallowedCommands,
        ),
        callbacks = SyncCallbacks(
            sessionCurrent = sessionCurrent,
            commitSessionState = commitSessionState,
            effectPermitted = effectPermitted,
            nowMs = nowMs,
            elapsedMs = elapsedMs,
        ),
    )

    private val client = transport.client
    private val http = transport.http
    private val state = transport.state
    private val deviceId = transport.deviceId
    private val capabilities = transport.capabilities
    private val capabilitiesProvider = transport.capabilitiesProvider
    private val dispatch = effects.dispatch
    private val media = effects.media
    private val contacts = effects.contacts
    private val contactPhotos = effects.contactPhotos
    private val cleanupMmsCiphertext = effects.cleanupMmsCiphertext
    private val messagingApp = effects.messagingApp
    private val phoneRules = effects.phoneRules
    private val processPendingSendCancellations = effects.processPendingSendCancellations
    private val publishNotificationDismissalStatus = effects.publishNotificationDismissalStatus
    private val notificationDismissals = effects.notificationDismissals
    private val retireSwallowedCommands = effects.retireSwallowedCommands
    private val sessionCurrent = callbacks.sessionCurrent
    private val commitSessionState = callbacks.commitSessionState
    private val effectPermitted = callbacks.effectPermitted
    private val nowMs = callbacks.nowMs
    private val elapsedMs = callbacks.elapsedMs
    private enum class GatewayPhase(val code: Long) {
        RECOVERY_WITHDRAW(1), CAPABILITIES(2), COMPACTION_CAPABILITY(3), BOOTSTRAP(4), BOOTSTRAP_DRAIN(5), DRAIN_BEFORE_RECEIVE(6), RECEIVE(7), DRAIN_AFTER_RECEIVE(8), SEND_CANCELLATIONS(23), RETIRE_SWALLOWED(24), CONTACT_REPAIR(9), NOTIFICATION_RECONCILE(10), NOTIFICATION_DISMISSAL_STATUS(26), NOTIFICATION_DISMISSALS(11), NOTIFICATION_MARK_READS(25), NOTIFICATION_PHONE_READS(21), RCS_READS(28), NOTIFICATION_TEST_DISMISSALS(12), CONTACTS(13), MEDIA(14), CONTACT_PHOTOS(15), UPLOAD(16), DISPATCH(17), FINAL_CONTACT_PHOTOS(18), FINAL_UPLOAD(19), MMS_CLEANUP(BackgroundDiagnostics.MMS_CLEANUP_PHASE), MESSAGING_APP(22), PHONE_RULES(BackgroundDiagnostics.PHONE_RULES_PHASE),
    }
    class PassResult(
        val more: Boolean,
        val failure: Exception?,
        val producersReady: Boolean,
        val accountPaused: Boolean = false,
        val commandsProgressed: Boolean = false,
        val carrierOnlyProofBlocked: Int = 0,
        /** Received, applied, drained or uploaded something. Counted only while diagnostics are enabled. */
        val progress: Boolean = false,
        val proofBlockedCommandIds: Set<String> = emptySet(),
    )

    private var more = false
    private var failure: Exception? = null
    private var snapshotForRepair: JSONObject? = null
    private val diagnosticsEnabled = SyncDiagnostics.enabled
    private var received = 0L
    private var snapshotReceived = 0L
    private var progressed = 0L
    private var uploaded = 0L
    /** Media uploads and downloads of this pass; diagnostics-only, like the counters above. */
    private var mediaTransferred = 0L
    /** Set by a soft rejection so the second upload phase of the same pass does not POST again. */
    private var uploadSoftRejected = false
    private var snapshotRemaining = 0L
    private var contactReadiness: BackgroundDiagnostics.GatewayReadiness? = null
    private var retentionAllowsProducers = false
    private var accountPaused = false
    private var commandsProgressed = false
    private var carrierOnlyProofBlocked = 0
    private val proofBlockedCommandIds = mutableSetOf<String>()

    /** Setup progress commits at most once per [SETUP_PROGRESS_WRITE_MS]; [SetupProgressWriter.flush] keeps the last value. */
    private val setupWriter = SetupProgressWriter()

    private inner class SetupProgressWriter {
        private var pending: GatewayStateStore.SetupProgressState? = null
        private var lastWriteMs: Long? = null

        fun offer(progress: GatewayStateStore.SetupProgressState) {
            val now = elapsedMs()
            val last = lastWriteMs
            if (last == null || now - last >= SETUP_PROGRESS_WRITE_MS) write(progress, now) else pending = progress
        }

        fun flush() {
            pending?.let { write(it, elapsedMs()) }
        }

        private fun write(progress: GatewayStateStore.SetupProgressState, now: Long) {
            pending = null
            lastWriteMs = now
            commitState { state.writeSetupProgress(progress) }
        }
    }

    fun run(): PassResult {
        ensureEffectsPermitted()
        if (state.phase == SyncPhase.RECOVERY_REQUIRED) {
            // Withdraw routes so the desktop stops offering this gateway; nothing else.
            phase(GatewayPhase.RECOVERY_WITHDRAW) { publish(SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false)); false }
            return PassResult(false, failure, false, accountPaused)
        }
        if (!runAttachmentRetention()) return PassResult(false, null, false)
        ensureEffectsPermitted()
        phase(GatewayPhase.CAPABILITIES) {
            publish(capabilitiesForPhase())
            false
        }
        // Probe even when live replay does not need a resync; unknown/failed capability is false.
        phase(GatewayPhase.COMPACTION_CAPABILITY) { probeSnapshotCapability(); false }
        when (state.phase) {
            SyncPhase.BOOTSTRAP -> phase(GatewayPhase.BOOTSTRAP) { bootstrap() }
            SyncPhase.BOOTSTRAP_DRAINING -> phase(GatewayPhase.BOOTSTRAP_DRAIN) { finishBootstrap() }
            SyncPhase.LIVE -> {
                // Contact repair must not disable legacy SMS/MMS. Receive live commands first:
                // importing an unread command only through a snapshot would make it historical.
                phase(GatewayPhase.DRAIN_BEFORE_RECEIVE) { drain() }
                val continuingSnapshot = client.snapshotProgress() != null
                phase(GatewayPhase.RECEIVE) { receive() }
                var applyRemaining = true
                phase(GatewayPhase.DRAIN_AFTER_RECEIVE) { applyRemaining = drain(); applyRemaining }
                phase(GatewayPhase.SEND_CANCELLATIONS) { processPendingSendCancellations() }
                // Core refuses while a snapshot stages or drains; a failure is recorded as a phase
                // failure and does not stop the dispatch phase below.
                phase(GatewayPhase.RETIRE_SWALLOWED) { retireSwallowedCommands() }
                if (!continuingSnapshot && !applyRemaining && client.contactRepairRequired() && client.serverCompactionSupported()) {
                    phase(GatewayPhase.CONTACT_REPAIR) { repairContactProjection() }
                }
                phase(GatewayPhase.NOTIFICATION_RECONCILE) { NotificationMirrorService.reconcile(); false }
                // Publishes before dismissals, so a computer sees this phone's block before any
                // dismissal it sent is applied. It needs no listener connection.
                phase(GatewayPhase.NOTIFICATION_DISMISSAL_STATUS) { publishNotificationDismissalStatus(); false }
                // Receive/apply precedes any OS effect and outbound upload. A disconnected listener
                // or revoked access leaves the durable core effect pending rather than completing it.
                phase(GatewayPhase.NOTIFICATION_DISMISSALS) { notificationDismissals(); false }
                // Mark-read follows dismissals and precedes phone reads; both are core-owned effects.
                phase(GatewayPhase.NOTIFICATION_MARK_READS) { NotificationMirrorService.runPendingMarkReads(); false }
                phase(GatewayPhase.NOTIFICATION_PHONE_READS) { NotificationMirrorService.runPhoneReads(); false }
                // Wakes the host's RCS read work only; a read that cannot run never fails or repeats the pass.
                optionalPhase(GatewayPhase.RCS_READS) { requestRcsReads(); false }
                // Synthetic records are core-only, so retire them without listener access.
                phase(GatewayPhase.NOTIFICATION_TEST_DISMISSALS) { NotificationTestCapture.applyDismissals(client); false }
                // Drain newly queued retention uses (such as pending_send from received media
                // commands or releases from cancellations/retirements) before producer, media,
                // and dispatch phases check retention.
                ensureEffectsPermitted()
                if (!runAttachmentRetention(onlyIfPending = true)) return PassResult(false, null, false)
                // Contacts follow receive/apply so incoming edits are journaled first.
                // The contact-photo phase scans the outbox backlog and waits for accepted uploads.
                if (mayEmit() && retentionAllowsProducers && !client.contactRepairRequired()) phase(GatewayPhase.CONTACTS) { contacts() }
                // Media is local encrypted work, but it must finish before its message envelope is
                // uploaded or a carrier command which references it can be dispatched.
                if (mayEmit()) phase(GatewayPhase.MEDIA) { transferMedia() }
                // Photo references are registered before the core releases those envelopes.
                if (mayPrepare() && retentionAllowsProducers) phase(GatewayPhase.CONTACT_PHOTOS) { contactPhotos() }
            }
            SyncPhase.RECOVERY_REQUIRED -> Unit
        }
        if (mayEmit()) phase(GatewayPhase.MESSAGING_APP) { messagingApp(); false }
        if (mayEmit()) optionalPhase(GatewayPhase.PHONE_RULES) { phoneRules() }
        if (mayEmit()) phase(GatewayPhase.UPLOAD) { upload() }
        if (mayEmit()) phase(GatewayPhase.DISPATCH) {
            dispatch().also { carrierOnlyProofBlocked += it.carrierOnlyProofBlocked; proofBlockedCommandIds.addAll(it.proofBlockedCommandIds) }.moreRemaining
        }
        // Envelopes sealed during the first upload may have produced new photo registrations.
        if (mayPrepare() && retentionAllowsProducers && state.phase == SyncPhase.LIVE) phase(GatewayPhase.FINAL_CONTACT_PHOTOS) { contactPhotos() }
        if (mayEmit()) phase(GatewayPhase.FINAL_UPLOAD) { upload() }
        if (mayEmit()) phase(GatewayPhase.MMS_CLEANUP) { cleanupMmsCiphertext(); false }
        if (diagnosticsEnabled) BackgroundDiagnostics.gateway(received, snapshotReceived, progressed, uploaded, snapshotRemaining, contactReadiness)
        val progress = diagnosticsEnabled && (received > 0L || snapshotReceived > 0L || progressed > 0L || uploaded > 0L || mediaTransferred > 0L)
        return PassResult(more, failure, retentionAllowsProducers, accountPaused, commandsProgressed, carrierOnlyProofBlocked, progress, proofBlockedCommandIds)
    }

    private fun mayEmit() = state.phase == SyncPhase.LIVE && state.outboxRejection == null
    private fun mayPrepare() = mayEmit() && state.softRejection == null

    /**
     * Runs the core-owned retention driver. Returns `false` only when the gateway session became
     * stale mid-flight so the caller can abort the obsolete pass immediately.
     */
    private fun runAttachmentRetention(onlyIfPending: Boolean = false): Boolean {
        try {
            if (onlyIfPending && (!retentionAllowsProducers || !client.attachmentRetentionProtocolEnabled() || !client.attachmentRetentionPreparationPending())) {
                return true
            }
            http.setAttachmentProducerReady(false)
            val retention = AttachmentRetentionDriver(client, http) { sessionCurrent() && effectPermitted() }
            when (retention.run()) {
                AttachmentRetentionDriver.Outcome.STALE -> {
                    ensureEffectsPermitted()
                    return false
                }
                AttachmentRetentionDriver.Outcome.DEFERRED -> {
                    retentionAllowsProducers = false
                    if (retention.accountPaused) accountPaused = true
                    else if (failure == null) failure = GatewayTransportException("retention negotiation deferred")
                }
                AttachmentRetentionDriver.Outcome.MORE -> {
                    retentionAllowsProducers = false
                    more = true
                }
                AttachmentRetentionDriver.Outcome.DRAINED, AttachmentRetentionDriver.Outcome.LEGACY -> {
                    retentionAllowsProducers = true
                    http.setAttachmentProducerReady(true)
                }
            }
        } catch (error: GatewayAuthException) {
            throw error
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            retentionAllowsProducers = false
            http.setAttachmentProducerReady(false)
            if (failure == null) failure = error
        }
        return true
    }

    private fun phase(phase: GatewayPhase, block: () -> Boolean) {
        try {
            ensureEffectsPermitted()
            if (SyncDiagnostics.measurePhase(phase.code, ::gatewayErrorKind, block = block)) more = true
        } catch (error: GatewayAuthException) {
            throw error
        } catch (_: GatewayAccountPausedException) {
            // Policy pause: this phase stops for the pass; the rest of the pass continues.
            accountPaused = true
        } catch (_: MobileBindingsException.SnapshotTooLarge) {
            // The refusing call already recorded the too-large marker and its kind; the failed phase keeps core_error 5.
        } catch (error: Exception) {
            val transient = error is IOException || error is JSONException ||
                error is MobileBindingsException || error is NumberFormatException
            if (!transient) throw error
            if (failure == null) failure = error
        } finally {
            // Writes the last throttled setup progress at the end of every phase, including after a stop.
            setupWriter.flush()
        }
    }

    /**
     * A phase that can never fail the pass. measurePhase records an ordinary failure as this phase's own record, so the
     * pass goes on and nothing is retried on its account. A cancellation is rethrown without any phase record, since a
     * cancelled pass is not a phase failure. Auth stays fatal; a JVM Error is not caught at all.
     */
    private fun optionalPhase(phase: GatewayPhase, block: () -> Boolean) {
        try {
            ensureEffectsPermitted()
            if (SyncDiagnostics.measurePhase(
                    phase.code,
                    ::gatewayErrorKind,
                    skipRecord = { it is CancellationException },
                    block = block,
                )
            ) more = true
        } catch (error: GatewayAuthException) {
            throw error
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            // Recorded by measurePhase; an optional phase neither sets the pass failure nor asks for a retry.
        }
    }

    private fun ensureEffectsPermitted() {
        if (!effectPermitted()) throw CancellationException("gateway pass cancelled")
    }

    /** Wakes the host read work when read sync is permitted and core lists a pending RCS read or a sweep continues. Never asks for another pass. */
    private fun requestRcsReads() {
        rcsReadPhaseWakes(
            gate = RcsReadWake.permitted,
            pending = { client.pendingRcsReadEffects(nowMs(), 1u).isNotEmpty() },
            sweepPending = RcsReadWake.sweepPending,
            wake = { RcsReadWake.notifyPending() },
        )
    }

    private fun publish(report: JSONObject) {
        val response = http.postJson("/v1/capabilities", report.toString())
        if (response.isAccountPolicyDenial()) throw GatewayAccountPausedException()
        requireOk(response)
    }

    private fun bootstrap(): Boolean {
        val progress = client.snapshotProgress() ?: run {
            if (!canBeginSnapshot()) return false
            try {
                beginSnapshot(NativeSnapshotPurpose.RESYNC)
            } catch (error: MobileBindingsException.InvalidRequest) {
                // InvalidRequest is generic: an unfinished drain of an already-published generation,
                // count above high water, or a malformed cut. Never infer which. Drain (harmless
                // either way), stay in BOOTSTRAP, and report for bounded retry; a fresh generation is
                // staged once begin succeeds.
                drain()
                throw error
            }
        }
        return when (stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = true)) {
            Stage.OWN_RECORDS -> {
                enterRecovery(RecoveryReason.REUSED_DEVICE_IDENTITY)
                false
            }
            Stage.FINISHED -> {
                commitState { state.advance(SyncPhase.BOOTSTRAP_DRAINING) }
                finishBootstrap()
            }
            Stage.STAGING -> (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
            Stage.DEFERRED -> false
        }
    }

    private fun finishBootstrap(): Boolean {
        val remaining = drain()
        if (!remaining) {
            commitState { state.advance(SyncPhase.LIVE) }
            publish(capabilitiesForPhase())
        }
        return remaining
    }

    /**
     * Resumes an existing snapshot generation, or starts one authoritative compaction snapshot.
     * The latch is core-owned and clears only when projection promotion commits.
     */
    private fun repairContactProjection(): Boolean {
        if (!client.contactRepairRequired()) return false
        if (!client.serverCompactionSupported()) {
            throw GatewayTransportException("contact repair requires compaction snapshot support")
        }
        // receive() already spent this pass's page budget on any staged snapshot.
        if (client.snapshotProgress() != null || client.snapshotProjectionStatus()?.state == uniffi.peppy_mobile_bindings.NativeSnapshotProjectionState.DRAINING) return false
        val cut = snapshotForRepair ?: return false
        // Repair only a cut replay has consumed. A fresh cut fetched here could include
        // unreceived SMS commands and permanently turn those commands into history.
        if (cut.getString("high_water_cursor") != client.receiveCursor()) return false
        if (!canBeginSnapshot()) return false
        val progress = beginSnapshot(NativeSnapshotPurpose.RESYNC, cut)
        val staging = stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = false, verifiedCut = cut)
        if (staging == Stage.DEFERRED) return false
        if (staging != Stage.FINISHED) return (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
        val draining = drain()
        val status = client.snapshotProjectionStatus()
        if (status?.state == uniffi.peppy_mobile_bindings.NativeSnapshotProjectionState.FAILED) {
            throw GatewayTransportException("contact repair projection failed${status.reason?.let { ": $it" }.orEmpty()}")
        }
        return draining
    }

    private fun receive(): Boolean {
        fun stageForReceive(progress: NativeSnapshotProgress, verifiedCut: JSONObject? = null): Boolean {
            return when (stage(progress, NativeSnapshotPurpose.RESYNC, detectOwnRecords = false, verifiedCut = verifiedCut)) {
                Stage.STAGING -> (client.snapshotProgress()?.receivedRecords ?: 0uL) > progress.receivedRecords
                Stage.DEFERRED -> false
                else -> true // A finished generation still has to drain.
            }
        }
        client.snapshotProgress()?.let {
            val verifiedCut = if (client.contactRepairRequired() && it.highWater == client.receiveCursor()) {
                JSONObject()
                    .put("high_water_cursor", it.highWater)
                    .put("record_count", it.expectedRecords.toString())
                    .put("compaction_supported", it.serverCompactionGeneration != null)
                    .apply { it.serverCompactionGeneration?.let { generation -> put("compaction_generation", generation) } }
            } else null
            return stageForReceive(it, verifiedCut)
        }
        repeat(RECEIVE_PAGES) { pageIndex ->
            if (pageIndex > 0) ensureEffectsPermitted()
            val cursor = client.receiveCursor()
            val response = http.get("/v1/events?after=$cursor&limit=$EVENT_PAGE")
            if (response.code == 409) {
                if (!canBeginSnapshot()) return false
                val progress = try {
                    beginSnapshot(NativeSnapshotPurpose.RESYNC)
                } catch (_: MobileBindingsException.InvalidRequest) {
                    return false // Drain independently requests continuation if work remains.
                }
                return stageForReceive(progress)
            }
            val page = JSONObject(checkBody(response))
            val events = page.getJSONArray("events")
            for (index in 0 until events.length()) {
                val event = events.getJSONObject(index)
                if (client.ingestRaw(event.getJSONObject("envelope").toString().toByteArray(Charsets.UTF_8), event.getString("cursor")).state == NativeIngestState.JOURNALED) {
                    commandsProgressed = true
                }
            }
            page.optString("high_water_cursor").takeIf { it.isNotBlank() }?.let(client::observeServerHighWater)
            if (diagnosticsEnabled) received += events.length().toLong()
            if (events.length() < EVENT_PAGE) return false
            // An unchanged full page alone does not justify continuation; retry on the next ordinary wake.
            if (client.receiveCursor() == cursor) return false
        }
        return true
    }

    /** DEFERRED: a too-large marker or an append refusal stopped staging; nothing more to do this pass. */
    private enum class Stage { STAGING, FINISHED, OWN_RECORDS, DEFERRED }

    /** One staging request: progress, an impossible cut (restart), or own-device history (reused identity). */
    private sealed interface StageStep {
        class Manifest(val progress: NativeSnapshotProgress) : StageStep
        class Downloaded(val progress: NativeSnapshotProgress, val count: Int) : StageStep
        object ManifestUnavailable : StageStep
        object Impossible : StageStep
        object OwnRecords : StageStep
    }

    private fun beginSnapshot(
        purpose: NativeSnapshotPurpose,
        cut: JSONObject? = null,
        manifestAllowed: Boolean = true,
    ): NativeSnapshotProgress {
        val start = cut ?: JSONObject(checkBody(http.get("/v1/snapshot")))
        val generation = snapshotCompactionState(start).generation
        val progress = try {
            if (purpose == NativeSnapshotPurpose.RESYNC && manifestAllowed && snapshotManifestSupported(start)) {
                client.beginSnapshotWithManifest(
                    start.getString("high_water_cursor"), start.getString("record_count").toULong(), generation,
                )
            } else {
                client.beginSnapshotWithCompaction(
                    start.getString("high_water_cursor"), start.getString("record_count").toULong(), purpose, generation,
                )
            }
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            // Record ceiling: nothing was downloaded, so the short recheck window applies. Restore never uses the marker.
            if (purpose == NativeSnapshotPurpose.RESYNC) commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.SNAPSHOT_BEGIN) }
            throw error
        }
        if (purpose == NativeSnapshotPurpose.RESYNC) {
            commitState { state.clearHistoryTooLarge() }
            setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.CHECKING))
        }
        return progress
    }

    private fun probeSnapshotCapability() {
        snapshotForRepair = null
        client.setServerCompactionSupported(false)
        client.setServerOriginTagsSupported(false)
        val declaration = http.postJson("/v1/compaction/capability", "{}")
        if (declaration.isAccountPolicyDenial()) return pauseCompactionProbe()
        if (declaration.code == 401 || declaration.code == 403) throw GatewayAuthException()
        // A 404 is an older server; any other unavailable declaration is likewise fail-closed.
        if (!declaration.ok) {
            client.setServerCompactionState(false, false)
            return
        }
        val response = http.get("/v1/snapshot")
        if (response.isAccountPolicyDenial()) return pauseCompactionProbe()
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        if (!response.ok) {
            client.setServerCompactionState(false, false)
            return
        }
        var capacityCut: JSONObject? = null
        val readinessJson = try {
            val cut = JSONObject(checkBody(response))
            val state = snapshotCompactionState(cut)
            client.setServerOriginTagsSupported(snapshotOriginTagsSupported(cut))
            val readiness = client.setServerCompactionState(state.generation != null, state.active)
            capacityCut = cut
            if (state.generation != null) snapshotForRepair = cut
            readiness
        } catch (error: Exception) {
            client.setServerCompactionState(false, false)
            client.setServerOriginTagsSupported(false)
            throw error
        }
        // Local admission bookkeeping must not revoke an independently verified server capability.
        runCatching {
            capacityCut?.let { cut -> client.recordRecoverySnapshotCapacity(cut.getString("high_water_cursor"), cut.getString("record_count").toULong()) }
        }.onFailure {
            if (SyncDiagnostics.enabled) SyncDiagnostics.record(SyncTraceEvent.NATIVE_CALL, SyncTraceField.PHASE to GatewayPhase.COMPACTION_CAPABILITY.code, SyncTraceField.CORE_ERROR to 1L)
        }
        // The returned readiness is diagnostic-only. Its parsing cannot change the capability
        // result, trigger the failure fallback above, or alter this pass's outcome.
        if (diagnosticsEnabled) contactReadiness = BackgroundDiagnostics.gatewayReadiness(readinessJson)
    }

    /** Compaction is unknown while the account is read-only; the pass continues without it. */
    private fun pauseCompactionProbe() {
        accountPaused = true
        client.setServerCompactionState(false, false)
    }

    /** Validates the canonical server fence; legacy snapshot metadata is explicitly unsupported. */
    private data class SnapshotCompactionState(val generation: String?, val active: Boolean)

    private fun snapshotCompactionState(start: JSONObject): SnapshotCompactionState {
        val supported = when (val value = start.opt("compaction_supported")) {
            null, JSONObject.NULL -> false
            is Boolean -> value
            else -> throw JSONException("compaction_supported")
        }
        val active = when (val value = start.opt("compaction_active")) {
            null, JSONObject.NULL -> false
            is Boolean -> value
            else -> throw JSONException("compaction_active")
        }
        if (!supported) return SnapshotCompactionState(null, active)
        val generation = start.opt("compaction_generation") as? String ?: throw JSONException("compaction_generation")
        if (generation.toULongOrNull()?.toString() != generation) throw JSONException("compaction_generation")
        return SnapshotCompactionState(generation, active)
    }

    private fun snapshotOriginTagsSupported(start: JSONObject): Boolean = when (val value = start.opt("origin_tags_supported")) {
        null, JSONObject.NULL -> false
        is Boolean -> value
        else -> throw JSONException("origin_tags_supported")
    }

    private fun snapshotManifestSupported(start: JSONObject): Boolean = when (val value = start.opt("manifest_supported")) {
        null, JSONObject.NULL -> false
        is Boolean -> value
        else -> throw JSONException("manifest_supported")
    }

    /**
     * Stages until complete or [SNAPSHOT_STAGE_BUDGET_MS] has elapsed. An impossible cut (server
     * 400/409, an empty page before the expected count, or a page the core refuses) restarts
     * staging from a fresh `/v1/snapshot` at most once per pass; a second failure is reported for
     * bounded WorkManager retry.
     */
    private fun stage(initial: NativeSnapshotProgress, purpose: NativeSnapshotPurpose, detectOwnRecords: Boolean, verifiedCut: JSONObject? = null): Stage {
        // A too-large marker blocks resuming and restarting alike: no staging request until an attempt is allowed.
        if (!canBeginSnapshot()) return Stage.DEFERRED
        var progress = initial
        var restarted = false
        val startedAt = elapsedMs()
        val withinBudget = { elapsedMs() - startedAt < SNAPSHOT_STAGE_BUDGET_MS }
        // A 404/405 manifest route stays unavailable for the rest of this call, restarts included.
        var manifestAllowed = true
        while (true) {
            ensureEffectsPermitted()
            if (progress.receivedRecords >= progress.expectedRecords) {
                client.finishSnapshot(progress.generation)
                // A completed generation (including one resumed after the window) ends the too-large state.
                commitState { state.clearHistoryTooLarge() }
                return Stage.FINISHED
            }
            if (!withinBudget()) return Stage.STAGING
            when (val step = if (progress.manifest) stageManifestPage(progress, detectOwnRecords, withinBudget) else stageRecordsPage(progress, SNAPSHOT_PAGE, detectOwnRecords)) {
                StageStep.OwnRecords -> return Stage.OWN_RECORDS
                StageStep.ManifestUnavailable -> {
                    if (!canBeginSnapshot()) return Stage.DEFERRED
                    manifestAllowed = false
                    progress = beginSnapshot(purpose, cut = if (restarted) null else verifiedCut, manifestAllowed = false)
                }
                StageStep.Impossible -> {
                    if (restarted) throw GatewayTransportException("snapshot cut unavailable")
                    if (!canBeginSnapshot()) return Stage.DEFERRED
                    restarted = true
                    // Re-fetches /v1/snapshot (also on the contact-repair path), as the existing restart does.
                    progress = beginSnapshot(purpose, manifestAllowed = manifestAllowed) // obsoletes the broken staging generation
                }
                is StageStep.Manifest -> progress = step.progress
                is StageStep.Downloaded -> progress = step.progress
            }
            setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.DOWNLOADING, progress.receivedRecords.toLong(), progress.expectedRecords.toLong()))
        }
    }

    /**
     * Verifies one manifest page against the journal, then downloads exactly the run the core reports
     * missing. A 404/405 manifest route is [StageStep.ManifestUnavailable]; a refused or malformed page
     * is [StageStep.Impossible], which restarts the cut like a refused records page.
     */
    private fun stageManifestPage(progress: NativeSnapshotProgress, detectOwnRecords: Boolean, withinBudget: () -> Boolean): StageStep {
        // The server clamps the limit to its 5,000 maximum, the value it advertises.
        val response = http.get(
            "/v1/snapshot/manifest?high_water=${progress.highWater}&after=${progress.lastCursor}&limit=$SNAPSHOT_MANIFEST_PAGE${progress.serverCompactionGeneration?.let { "&compaction_generation=$it" } ?: ""}",
        )
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        if (response.code == 404 || response.code == 405) return StageStep.ManifestUnavailable
        if (response.code == 400 || response.code == 409) return StageStep.Impossible
        val entries = parseManifestEntries(checkBody(response)) ?: return StageStep.Impossible
        if (entries.isEmpty()) return StageStep.Impossible
        val manifest = try {
            client.appendSnapshotManifest(progress.generation, entries)
        } catch (_: MobileBindingsException.InvalidRequest) {
            return StageStep.Impossible
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.DOWNLOAD_BYTE_CAP) }
            throw error
        }
        var next = manifest.progress
        var missing = manifest.missing.toInt()
        while (missing > 0) {
            // A stop returns the last staged cursor: the core resumes the same manifest page from there.
            ensureEffectsPermitted()
            if (!withinBudget()) return StageStep.Manifest(next)
            when (val step = stageRecordsPage(next, minOf(missing, SNAPSHOT_PAGE), detectOwnRecords)) {
                is StageStep.Downloaded -> {
                    next = step.progress
                    missing -= step.count
                }
                else -> return step
            }
        }
        return StageStep.Manifest(next)
    }

    /** Strict manifest entries: `cursor` and `digest` are JSON strings and `flags` a JSON integer 0..3. Null when malformed. */
    private fun parseManifestEntries(body: String): List<NativeSnapshotManifestEntry>? {
        val entries = try {
            JSONObject(body).getJSONArray("entries")
        } catch (_: JSONException) {
            return null
        }
        val parsed = ArrayList<NativeSnapshotManifestEntry>(entries.length())
        for (index in 0 until entries.length()) {
            val entry = entries.optJSONObject(index) ?: return null
            val cursor = entry.opt("cursor") as? String ?: return null
            val digest = entry.opt("digest") as? String ?: return null
            val flags = entry.opt("flags") as? Int ?: return null
            if (flags !in 0..3) return null
            parsed += NativeSnapshotManifestEntry(cursor, digest, flags.toUByte())
        }
        return parsed
    }

    private fun stageRecordsPage(progress: NativeSnapshotProgress, limit: Int, detectOwnRecords: Boolean): StageStep {
        val response = http.get(
            "/v1/snapshot/records?high_water=${progress.highWater}&after=${progress.lastCursor}&limit=$limit${progress.serverCompactionGeneration?.let { "&compaction_generation=$it" } ?: ""}",
        )
        if (response.code == 401 || response.code == 403) throw GatewayAuthException()
        val page = if (response.ok) JSONObject(checkBody(response)).getJSONArray("records") else null
        if (response.code == 400 || response.code == 409 || page?.length() == 0) return StageStep.Impossible
        if (page == null) throw GatewayTransportException("HTTP ${response.code}")
        val records = (0 until page.length()).map { index ->
            val row = page.getJSONObject(index)
            val envelope = row.getJSONObject("envelope")
            if (detectOwnRecords && envelope.optString("producer_device_id") == deviceId) return StageStep.OwnRecords
            NativeRawSnapshotRecord(row.getString("cursor"), envelope.toString().toByteArray(Charsets.UTF_8))
        }
        val staged = try {
            client.appendSnapshotRawPage(progress.generation, records)
        } catch (_: MobileBindingsException.InvalidRequest) {
            return StageStep.Impossible
        } catch (error: MobileBindingsException.SnapshotTooLarge) {
            // Byte cap after a download: the failed phase keeps core_error 5, with no worker failure and no retry.
            commitState { state.recordHistoryTooLarge(nowMs(), HistoryTooLargeKind.DOWNLOAD_BYTE_CAP) }
            throw error
        }
        if (diagnosticsEnabled) snapshotReceived += records.size.toLong()
        return StageStep.Downloaded(staged, records.size)
    }

    /** `applied == 0` is not completion; only `snapshotRemaining == 0` ends a snapshot drain. */
    private fun drain(): Boolean {
        val startedAt = elapsedMs()
        var liveBatches = 0
        var snapshotDraining = false
        while (snapshotDraining || liveBatches < APPLY_BATCHES) {
            ensureEffectsPermitted()
            if (snapshotDraining && elapsedMs() - startedAt >= SNAPSHOT_DRAIN_BUDGET_MS) return true

            val report = client.applyPending(APPLY_BATCH.toULong())
            val progressed = report.applied + report.quarantined + report.drained + report.superseded
            if (progressed > 0uL) commandsProgressed = true
            if (diagnosticsEnabled) {
                this.progressed += progressed.toLong()
                snapshotRemaining = report.snapshotRemaining.toLong()
            }
            snapshotDraining = report.snapshotRemaining > 0uL
            if (snapshotDraining) {
                setupWriter.offer(GatewayStateStore.SetupProgressState(GatewayStateStore.SetupPhase.ORGANIZING, remaining = report.snapshotRemaining.toLong()))
            } else {
                liveBatches++
                if (progressed < APPLY_BATCH.toULong()) return false
            }
        }
        return true
    }

    private fun upload(): Boolean {
        if (uploadSoftRejected) return false
        val batch = client.pendingOutboxJsonBatch(OUTBOX_BATCH.toULong())
        if (batch.isEmpty()) commitState { if (state.softRejection != null) state.clearSoftRejection() }
        for (envelope in batch) {
            ensureEffectsPermitted()
            val response = http.postJson("/v1/events", envelope)
            commitState { }
            when {
                response.ok -> {
                    client.ackOutbox(JSONObject(envelope).getString("envelope_id"))
                    commitState {
                        if (state.softRejection != null) {
                            state.clearSoftRejection()
                            more = true
                        }
                    }
                    if (diagnosticsEnabled) uploaded++
                    if (SyncDiagnostics.enabled) SyncDiagnostics.record(SyncTraceEvent.OUTBOX_ACK, SyncTraceField.COUNT to 1)
                }
                // Paused, not rejected: envelopes stay pending and unacked until access returns.
                response.isAccountPolicyDenial() -> {
                    // Like a soft rejection, the final upload of this pass does not POST again.
                    accountPaused = true
                    uploadSoftRejected = true
                    return false
                }
                response.code == 401 -> throw GatewayAuthException()
                response.code == 409 && response.errorCode == "idempotency_conflict" -> {
                    enterRecovery(RecoveryReason.PRODUCER_CONFLICT)
                    return false
                }
                response.code in 400..499 && response.code != 408 && response.code != 429 -> {
                    // Never acked (that would be a lie). A server code is a permanent decision; a
                    // code-less rejection may be transient infrastructure, so it is retried on later
                    // passes while DISPATCH still runs (mayEmit stays true) until it escalates.
                    val code = response.errorCode
                    commitState {
                        if (code != null) {
                            state.rejectOutbox(code)
                        } else {
                            val now = nowMs()
                            val soft = state.recordSoftRejection("http_${response.code}", now)
                            if (soft.escalates(now)) state.rejectOutbox(soft.code)
                            uploadSoftRejected = true
                        }
                    }
                    return false
                }
                else -> throw GatewayTransportException("HTTP ${response.code}")
            }
        }
        return batch.size >= OUTBOX_BATCH
    }

    private fun transferMedia(): Boolean {
        val result = media()
        if (diagnosticsEnabled) mediaTransferred += (result.uploaded + result.downloaded).toLong()
        when {
            result.failures.any { it.reason == MMS_ACCOUNT_PAUSED_REASON } -> {
                accountPaused = true
                return false
            }
            result.failures.any { it.reason == "auth" } -> throw GatewayAuthException()
            // The retained core queue retries on a later bounded gateway pass. Retrying this
            // otherwise productive pass would exhaust its WorkManager backoff on one attachment.
            result.failures.any { it.reason == "transient" } ->
                return result.more && (result.uploaded > 0 || result.downloaded > 0)
            // Quota and permanent errors remain in the local media queue for user-visible MMS
            // health/recovery. They must not reject unrelated SMS outbox envelopes.
            else -> return result.more && result.failures.none { it.reason in setOf("quota", "permanent", "invalid_media") }
        }
    }

    /** Durable app state first, then (best effort) the core's own restore guard. */
    private fun enterRecovery(reason: RecoveryReason) {
        commitState { state.requireRecovery(reason) }
        if (!sessionCurrent()) throw StaleGatewaySessionException()
        try {
            beginSnapshot(NativeSnapshotPurpose.RESTORE)
        } catch (_: Exception) {
            // The durable app state alone already blocks upload and carrier work.
        }
    }

    private fun commitState(commit: () -> Unit) {
        if (!commitSessionState(commit)) throw StaleGatewaySessionException()
    }

    private fun requireOk(result: HttpResult) {
        if (result.code == 401 || result.code == 403) throw GatewayAuthException()
        if (!result.ok) throw GatewayTransportException("HTTP ${result.code}")
    }

    private fun checkBody(result: HttpResult): String {
        requireOk(result)
        return result.body ?: throw GatewayTransportException("empty body")
    }

    private fun canBeginSnapshot(): Boolean = state.snapshotAttemptAllowed(nowMs())

    private fun capabilitiesForPhase(): JSONObject = when (state.phase) {
        SyncPhase.BOOTSTRAP, SyncPhase.BOOTSTRAP_DRAINING ->
            SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false, setupState = "importing")
        SyncPhase.LIVE -> JSONObject((capabilitiesProvider?.invoke() ?: capabilities).toString()).apply {
            getJSONObject("capabilities").put("setup", JSONObject().put("state", "ready"))
        }
        SyncPhase.RECOVERY_REQUIRED -> SimRoutes.capabilityReport(emptyList(), sendPermissionGranted = false)
    }

    companion object {
        const val EVENT_PAGE = 50
        const val RECEIVE_PAGES = 4
        const val SNAPSHOT_PAGE = 200
        const val SNAPSHOT_STAGE_BUDGET_MS = 20_000L
        /** The server's manifest maximum; a resumed generation needs no advertisement fetch. */
        const val SNAPSHOT_MANIFEST_PAGE = 5_000
        const val APPLY_BATCHES = 4
        const val APPLY_BATCH = 50
        const val SNAPSHOT_DRAIN_BUDGET_MS = 20_000L
        /** Minimum spacing of persisted setup-progress commits during a pass; the last value is always flushed. */
        const val SETUP_PROGRESS_WRITE_MS = 1_000L
        const val OUTBOX_BATCH = 50
    }
}

/** Transport collaborators of one gateway pass: the core client, authenticated HTTP, durable state, and device identity. */
internal class SyncTransport(
    val client: NativeClientInterface,
    val http: GatewayHttp,
    val state: GatewayStateStore,
    val deviceId: String,
    val capabilities: JSONObject,
    val capabilitiesProvider: (() -> JSONObject)? = null,
)

/** Host effects run by the pass's phases; the production caller or a test supplies each one. */
internal class SyncEffectRunners(
    val dispatch: () -> DispatchSummary,
    val media: () -> MmsTransferResult,
    val contacts: () -> Boolean,
    val contactPhotos: () -> Boolean,
    val cleanupMmsCiphertext: () -> Unit,
    val messagingApp: () -> Unit,
    val phoneRules: () -> Boolean,
    val processPendingSendCancellations: () -> Boolean,
    val publishNotificationDismissalStatus: () -> Unit,
    val notificationDismissals: () -> Unit,
    val retireSwallowedCommands: () -> Boolean,
)

/** Fences, atomic commits, and clocks that gate a pass: session currency, effect permission, and time sources. */
internal class SyncCallbacks(
    val sessionCurrent: () -> Boolean,
    val commitSessionState: (() -> Unit) -> Boolean,
    val effectPermitted: () -> Boolean,
    val nowMs: () -> Long,
    val elapsedMs: () -> Long,
)
