package dev.peppy.mobile.googlemessages

import android.content.Context
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import dev.peppy.mobile.gateway.NativeGateway
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONArray
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeRcsBootstrapResolution
import uniffi.peppy_mobile_bindings.NativeRcsCreateAndClaimStatus
import uniffi.peppy_mobile_bindings.NativeRcsCreateAndClaimVerdict
import uniffi.peppy_mobile_bindings.NativeRcsLinkOwnershipClaimOutcome
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerification
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict
import uniffi.peppy_mobile_bindings.NativeRcsReactionEntry
import uniffi.peppy_mobile_bindings.gatewayCreateAndClaimRcsConversationJson
import uniffi.peppy_mobile_bindings.gatewayNextRcsContextTuple
import uniffi.peppy_mobile_bindings.gatewayNextRcsMappingRevision
import uniffi.peppy_mobile_bindings.gatewayResolveRcsBootstrapCandidates
import uniffi.peppy_mobile_bindings.gatewayResolveRcsBootstrapConversations
import uniffi.peppy_mobile_bindings.gatewayVerifyRcsMappingVerdict
import uniffi.peppy_mobile_bindings.rcsCanonicalizerRevision

/** One candidate handed to core resolution, with the live trigger's sent time when a live record is waiting. */
internal data class BootstrapCandidateInput(
    val participantIdentity: String,
    val googleConversationId: String,
    val lastMessageMs: Long?,
    val liveTriggerSentAtMs: Long?,
)

internal interface RcsBootstrapCorePort {
    fun ownedGoogleIds(): Set<String>
    fun resolve(candidates: List<Pair<String, String>>): List<NativeRcsBootstrapResolution>
    fun resolveCandidates(candidates: List<BootstrapCandidateInput>, nowMs: Long): List<NativeRcsBootstrapResolution> =
        resolve(candidates.map { it.participantIdentity to it.googleConversationId })
    fun tuple(snapshot: JSONObject): RcsNativeContextTuple
    fun revision(conversationId: String): ULong
    fun lifecycleGeneration(): ULong?
    fun verify(observation: String, nowMs: Long): NativeRcsMappingVerdict
    fun claim(json: String): NativeRcsLinkOwnershipClaimOutcome
    fun createAndClaim(requestJson: String, nowMs: Long): NativeRcsCreateAndClaimVerdict =
        NativeRcsCreateAndClaimVerdict(NativeRcsCreateAndClaimStatus.REFUSED, null, 0uL, 0L, false, false, false, "ineligible_conversation")
    fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long): Boolean = false
}

internal interface RcsBootstrapLinkPort {
    fun candidateSnapshot(): String
    fun observe(request: String): String
    fun fetchGap(googleId: String, cursor: String = ""): String = "{\"code\":\"unavailable\"}"
}

internal interface RcsBootstrapClock { fun nowMs(): Long }

/**
 * Bounded snapshot-order reconciliation. The Go snapshot exposes `last_message_ms` for recency ordering.
 *
 * A targeted run returns one [RcsBootstrapResult] for its key. Refusals that a retry cannot change are terminal.
 * Every other failure is transient; see [RcsBootstrapResult] for the classification.
 */
internal class RcsLinkBootstrap(
    private val core: RcsBootstrapCorePort,
    private val link: RcsBootstrapLinkPort,
    private val routeReader: RcsNativeRouteReader,
    private val clock: RcsBootstrapClock = object : RcsBootstrapClock { override fun nowMs() = System.currentTimeMillis() },
    private val publish: (Collection<String>) -> Unit = {},
    private val sweep: (String) -> RcsRecoveryResult = { RcsRecoveryResult.ABORTED },
    private val current: () -> Boolean = { true },
    private val peekLiveTrigger: (String) -> LiveTriggerRecord? = { null },
    private val clearLiveTrigger: (String, LiveTriggerRecord) -> Unit = { _, _ -> },
    private val requestMediaReceive: () -> Unit = {},
    private val requestUpload: () -> Unit = {},
    private val requestReactionUpload: () -> Unit = {},
    private val deliverOwnedLiveTrigger: (String, String) -> Boolean = { _, _ -> true },
) {
    private var continuationGoogleId: String? = null
    private val cooldownLock = Any()
    private val unresolvedCooldown = LinkedHashMap<String, UnresolvedMemo>()
    private val probeContinuations = LinkedHashMap<String, ProbeContinuation>()
    private var cooldownGeneration = 0L

    fun invalidateUnresolvedCache() = synchronized(cooldownLock) {
        unresolvedCooldown.clear()
        probeContinuations.clear()
        cooldownGeneration += 1
    }

    constructor(context: Context, lease: LinkHandleLease, current: () -> Boolean = { true }) : this(
        GeneratedRcsBootstrapCorePort(NativeGateway.open(context.applicationContext)),
        object : RcsBootstrapLinkPort {
            override fun candidateSnapshot() = lease.handle.conversationCandidateSnapshot()
            override fun observe(request: String) = lease.handle.bootstrapRcsObservation(request)
            override fun fetchGap(googleId: String, cursor: String) = lease.handle.fetchRcsGap(googleId, cursor)
        },
        RcsNativeAndroidRouteReader(context, RcsNativeClock(System::currentTimeMillis)),
        publish = { ids ->
            NativeGateway.open(context.applicationContext)?.let { client ->
                RcsEligibilityPublisher(GeneratedRcsEligibilityPublisherPort(client), current).publish(ids)
            }
        },
        sweep = { googleId -> LinkRuntime.resumeRcsReceiveConversation(lease, googleId, AtomicBoolean()) },
        current = current,
        peekLiveTrigger = { googleId -> GoogleMessagesLinkService.peekLiveTrigger(googleId, lease.generation) },
        clearLiveTrigger = { googleId, consumed -> GoogleMessagesLinkService.clearLiveTrigger(googleId, consumed) },
        requestMediaReceive = GoogleMessagesLinkService::requestRcsMediaReceive,
        requestUpload = { GatewayWork.enqueueAfterCapture(context.applicationContext, GatewayEnqueueCause.RCS_BOOTSTRAP) },
        requestReactionUpload = { GatewayWork.enqueueAfterCapture(context.applicationContext, GatewayEnqueueCause.RCS_REACTION_RECEIVE) },
        deliverOwnedLiveTrigger = { _, recordJson -> LinkRuntime.ingestOwnedRcsLiveRecord(lease, recordJson) },
    )

    fun run(targetGoogleId: String? = null): RcsBootstrapResult {
        if (!current()) {
            if (targetGoogleId == null) recordGoogleMessagesLinkEvent(STEP_KIND, "stopped", 0)
            return RcsBootstrapResult.STOPPED
        }
        val snapshot = parseSnapshot() ?: return transient("snapshot_unavailable")
        val lifecycleGeneration = quietly { core.lifecycleGeneration() } ?: return transient("lifecycle_failed")
        val owned = quietly { core.ownedGoogleIds() } ?: return transient("owned_failed")
        if (targetGoogleId != null && targetGoogleId in owned) {
            removeUnresolved(targetGoogleId)
            clearProbeContinuation(targetGoogleId)
            val recovery = sweepConversation(targetGoogleId)
            val flushed = flushPendingLiveTrigger(targetGoogleId)
            return if (flushed) recovery.toBootstrapResult() else RcsBootstrapResult.TRANSIENT
        }
        val candidates = eligibleCandidates(snapshot, targetGoogleId)
        if (targetGoogleId != null && candidates.isEmpty()) return RcsBootstrapResult.TRANSIENT
        val claimed = mutableListOf<String>()
        var transient = false
        var attempted = 0
        var creationsAttempted = 0
        var hitCreationCap = false
        var reactionsIngested = false
        var targetResult: RcsBootstrapResult? = null
        val unowned = candidates.filter { it.googleId !in owned }
        val (resolveGeneration, attemptedCandidates) = if (targetGoogleId == null) {
            val nowMs = clock.nowMs()
            synchronized(cooldownLock) {
                if (unresolvedCooldown.isNotEmpty() && owned.isNotEmpty()) unresolvedCooldown.keys.removeAll(owned)
                val filtered = unowned.filterNot { isCooledDownLocked(it, nowMs) }
                cooldownGeneration to filtered.take(MAX_CANDIDATES)
            }
        } else {
            synchronized(cooldownLock) { cooldownGeneration } to unowned.take(MAX_CANDIDATES)
        }
        if (targetGoogleId == null && unowned.isEmpty()) {
            recordGoogleMessagesLinkEvent(STEP_KIND, if (candidates.isEmpty()) "no_candidates" else "all_owned", 0)
        }
        try {
            if (attemptedCandidates.isNotEmpty()) {
                val triggers = attemptedCandidates.associate { it.googleId to peekLiveTrigger(it.googleId) }
                val resolutions = quietly {
                    core.resolveCandidates(
                        attemptedCandidates.map { BootstrapCandidateInput(it.number, it.googleId, it.lastMessageMs, triggers[it.googleId]?.sentAtMs) },
                        clock.nowMs(),
                    )
                } ?: return transient("resolve_failed")
                for ((candidate, resolution) in attemptedCandidates.zip(resolutions)) {
                    if (!current()) {
                        if (targetGoogleId == null) recordGoogleMessagesLinkEvent(STEP_KIND, "stopped", 0)
                        return RcsBootstrapResult.STOPPED
                    }
                    if (attempted == MAX_CANDIDATES) break
                    val creation = resolution is NativeRcsBootstrapResolution.Create
                    if (creation && targetGoogleId == null && creationsAttempted >= MAX_CREATIONS_PER_RUN) {
                        // Capped creations stay behind the continuation so the next untargeted run reaches them first.
                        transient = true
                        hitCreationCap = true
                        continue
                    }
                    attempted += 1
                    if (targetGoogleId == null && !hitCreationCap) continuationGoogleId = candidate.googleId
                    if (creation) creationsAttempted += 1
                    val outcome = attempt(
                        candidate,
                        resolution,
                        snapshot,
                        lifecycleGeneration,
                        resolveGeneration,
                        targetGoogleId == null,
                        triggers[candidate.googleId],
                    ) { reactionsIngested = true }
                    val result = outcome.toBootstrapResult()
                    if (result == RcsBootstrapResult.TRANSIENT) transient = true
                    if (targetGoogleId != null) targetResult = result
                    if (outcome is Attempt.Claimed) claimed += outcome.conversationId
                }
            }
        } finally {
            if (claimed.isNotEmpty()) {
                runCatching { publish(claimed) }
                runCatching { requestUpload() }
            }
            if (reactionsIngested) runCatching { requestReactionUpload() }
        }
        if (!current()) {
            if (targetGoogleId == null) recordGoogleMessagesLinkEvent(STEP_KIND, "stopped", 0)
            return RcsBootstrapResult.STOPPED
        }
        if (targetGoogleId == null) return if (transient) RcsBootstrapResult.TRANSIENT else RcsBootstrapResult.COMPLETE
        if (targetResult != RcsBootstrapResult.COMPLETE) recordGoogleMessagesLinkEvent("link", "rcs_bootstrap_failed", 0)
        return targetResult ?: RcsBootstrapResult.STOPPED
    }

    private fun attempt(
        candidate: Candidate,
        resolution: NativeRcsBootstrapResolution,
        snapshot: JSONObject,
        lifecycleGeneration: ULong,
        resolveGeneration: Long,
        untargeted: Boolean,
        liveTrigger: LiveTriggerRecord?,
        onReactionsIngested: () -> Unit,
    ): Attempt {
        if (resolution is NativeRcsBootstrapResolution.Create) {
            return attemptCreate(candidate, snapshot, lifecycleGeneration, resolveGeneration, untargeted, liveTrigger, onReactionsIngested)
        }
        val conversationId = (resolution as? NativeRcsBootstrapResolution.Resolved)?.conversationId ?: run {
            if (untargeted && resolution.shouldCooldown()) recordUnresolved(candidate, resolveGeneration)
            return transientAttempt(resolution.diagnosticCode())
        }
        return attemptResolved(conversationId, candidate, snapshot, lifecycleGeneration, liveTrigger)
    }

    /** Creates and claims a conversation for an unindexed 1:1 peer, from the gap page's first page and any live record. */
    private fun attemptCreate(
        candidate: Candidate,
        snapshot: JSONObject,
        lifecycleGeneration: ULong,
        resolveGeneration: Long,
        untargeted: Boolean,
        liveTrigger: LiveTriggerRecord?,
        onReactionsIngested: () -> Unit,
    ): Attempt {
        val saved = synchronized(cooldownLock) {
            probeContinuations[candidate.googleId]?.takeIf { it.lastMessageMs == candidate.lastMessageMs }?.let {
                it.copy(signals = it.signals?.let(::copyJsonArray))
            } ?: run {
                probeContinuations.remove(candidate.googleId)
                null
            }
        }
        var cursor = saved?.cursor ?: ""
        val seenCursors = saved?.seenCursors?.toMutableSet() ?: mutableSetOf()
        seenCursors.add(cursor)
        var page: JSONObject
        var records: JSONArray?
        val collectedSignals = saved?.signals ?: JSONArray()
        val seenSignals = (0 until collectedSignals.length()).map { collectedSignals.get(it).toString() }.toMutableSet()
        var pages = 0
        while (true) {
            val pageJson = quietly { link.fetchGap(candidate.googleId, cursor) }
            val fetched = pageJson?.let { quietly { JSONObject(it) } }
            if (fetched == null || fetched.optString("code") != "ok") {
                clearProbeContinuation(candidate.googleId)
                val refusal = fetched?.optString("refusal").orEmpty()
                if (refusal == "conversation_unsupported_type" || refusal == "conversation_missing") {
                    if (untargeted) recordUnresolved(candidate, resolveGeneration)
                    liveTrigger?.let { clearLiveTrigger(candidate.googleId, it) }
                    return transientAttempt("not_mapped")
                }
                return transientAttempt("observe_failed")
            }
            page = fetched
            pages += 1
            records = page.optJSONArray("records")
            page.optJSONArray("signals")?.let { signals ->
                for (index in 0 until signals.length()) {
                    if (collectedSignals.length() >= MAX_CREATE_PROBE_SIGNALS) break
                    val signal = signals.get(index)
                    if (seenSignals.add(signal.toString())) collectedSignals.put(signal)
                }
            }
            val newestMs = page.optLong("newest_ms")
            val nextCursor = page.optString("next_cursor")
            val canContinue = (records?.length() ?: 0) == 0 && page.optBoolean("has_more") &&
                !(newestMs > 0L && newestMs < clock.nowMs() - MAX_CREATE_HISTORY_AGE_MS) &&
                nextCursor.isNotEmpty() && seenCursors.size < MAX_CREATE_PROBE_CURSORS && seenCursors.add(nextCursor)
            if (!canContinue || pages >= MAX_CREATE_PROBE_PAGES) {
                if (canContinue && pages >= MAX_CREATE_PROBE_PAGES) {
                    saveProbeContinuation(candidate, nextCursor, collectedSignals, seenCursors, resolveGeneration)
                } else {
                    clearProbeContinuation(candidate.googleId)
                }
                break
            }
            cursor = nextCursor
        }
        val sawAnySignals = collectedSignals.length() > 0
        if (liveTrigger == null && (records == null || records.length() == 0)) {
            val newestMs = page.optLong("newest_ms")
            if (untargeted && (!page.optBoolean("has_more") ||
                    (newestMs > 0L && newestMs < clock.nowMs() - MAX_CREATE_HISTORY_AGE_MS))) {
                recordUnresolved(candidate, resolveGeneration)
            }
            return transientAttempt("create_no_recent_records")
        }
        // Go marks non-empty pages as having more; core also forces it for signals. Preserve earlier signals
        // and sweep because below-floor records can otherwise make core finish recovery early.
        if (sawAnySignals) page.put("signals", copyJsonArray(collectedSignals))
        val tuple = quietly { core.tuple(snapshot) } ?: return transientAttempt("tuple_failed")
        val route = quietly { routeReader.currentRoute() } ?: return transientAttempt("route_unavailable")
        val proof = quietly { observe(candidate.googleId, snapshot, tuple, 1uL, route) }
            ?: return transientAttempt("observe_failed")
        val request = JSONObject()
            .put("observationJson", proof)
            .put("expectedLifecycleGeneration", lifecycleGeneration.toLong())
            .put("expectedLinkGeneration", tuple.linkGeneration.toLong())
            .put("expectedSessionGeneration", tuple.sessionGeneration.toLong())
            .put("expectedContextRevision", tuple.contextRevision.toLong())
            .put("firstPageJson", page.toString())
        liveTrigger?.let { request.put("liveRecordJson", it.recordJson) }
        val verdict = quietly { core.createAndClaim(request.toString(), clock.nowMs()) }
            ?: return transientAttempt("claim_failed")
        return when (verdict.status) {
            NativeRcsCreateAndClaimStatus.CREATED -> {
                val conversationId = verdict.conversationId ?: return transientAttempt("claim_failed")
                liveTrigger?.let { clearLiveTrigger(candidate.googleId, it) }
                removeUnresolved(candidate.googleId)
                clearProbeContinuation(candidate.googleId)
                recordGoogleMessagesLinkEvent(STEP_KIND, "created", 0)
                recordGoogleMessagesLinkEvent(STEP_KIND, "claimed", 0)
                val liveReactionFacts = liveTrigger?.recordJson?.let { quietly { reactionFactsOf(it) } }
                val pageReactionFacts = LinkedHashMap<String, RcsReactionFacts>()
                (0 until (records?.length() ?: 0)).mapNotNull { records?.optJSONObject(it)?.toString() }
                    .mapNotNull { quietly { reactionFactsOf(it) } }
                    .filterNot { it.googleMessageId == liveReactionFacts?.googleMessageId }
                    .forEach { pageReactionFacts[it.googleMessageId] = it }
                if (pageReactionFacts.values.map { ingestReactions(it) }.any { it }) onReactionsIngested()
                if (verdict.mediaReceiveNeeded) runCatching { requestMediaReceive() }
                val recovery = if (verdict.needsMoreRecovery || sawAnySignals) {
                    sweepConversation(candidate.googleId)
                } else {
                    RcsRecoveryResult.COMPLETE
                }
                if (liveReactionFacts != null && ingestReactions(liveReactionFacts)) onReactionsIngested()
                val flushed = if (peekLiveTrigger(candidate.googleId) !== liveTrigger) flushPendingLiveTrigger(candidate.googleId) else true
                Attempt.Claimed(conversationId, if (flushed) recovery else RcsRecoveryResult.INCOMPLETE)
            }
            NativeRcsCreateAndClaimStatus.ALREADY_RESOLVED -> {
                clearProbeContinuation(candidate.googleId)
                val conversationId = verdict.conversationId ?: return transientAttempt("claim_failed")
                attemptResolved(conversationId, candidate, snapshot, lifecycleGeneration, liveTrigger)
            }
            NativeRcsCreateAndClaimStatus.NOT_READY -> transientAttempt("unresolved_deferred")
            NativeRcsCreateAndClaimStatus.NO_RECENT_MESSAGES -> {
                clearProbeContinuation(candidate.googleId)
                liveTrigger?.let { clearLiveTrigger(candidate.googleId, it) }
                if (untargeted) recordUnresolved(candidate, resolveGeneration)
                transientAttempt("create_no_recent_records")
            }
            NativeRcsCreateAndClaimStatus.REFUSED -> {
                verdict.refusalCode?.let { recordGoogleMessagesLinkEvent(REFUSAL_KIND, it, 0) }
                if (verdict.refusalCode in PERMANENT_CREATE_REFUSALS) {
                    clearProbeContinuation(candidate.googleId)
                    if (untargeted) recordUnresolved(candidate, resolveGeneration)
                    liveTrigger?.let { clearLiveTrigger(candidate.googleId, it) }
                }
                transientAttempt("not_mapped")
            }
        }
    }

    /** Shared by a resolved conversation and an already-resolved create: observe, verify, claim, then sweep. */
    private fun attemptResolved(
        conversationId: String,
        candidate: Candidate,
        snapshot: JSONObject,
        lifecycleGeneration: ULong,
        liveTrigger: LiveTriggerRecord?,
    ): Attempt {
        val tuple = quietly { core.tuple(snapshot) } ?: return transientAttempt("tuple_failed")
        val revision = quietly { core.revision(conversationId) } ?: return transientAttempt("revision_failed")
        val route = quietly { routeReader.currentRoute() } ?: return transientAttempt("route_unavailable")
        val proof = quietly { observe(candidate.googleId, snapshot, tuple, revision, route) }
            ?: return transientAttempt("observe_failed")
        val verification = quietly { core.verify(proof, clock.nowMs()) } ?: return transientAttempt("verify_failed")
        if (verification.verification != NativeRcsMappingVerification.MAPPED) {
            verification.refusalCode?.let { recordGoogleMessagesLinkEvent(REFUSAL_KIND, it, 0) }
            return transientAttempt("not_mapped")
        }
        val outcome = quietly {
            core.claim(claimJson(conversationId, candidate.googleId, revision, tuple, lifecycleGeneration))
        } ?: return transientAttempt("claim_failed")
        if (outcome != NativeRcsLinkOwnershipClaimOutcome.CLAIMED) return transientAttempt("not_claimed")
        val recovery = sweepConversation(candidate.googleId)
        var flushed = true
        liveTrigger?.let {
            flushed = deliverOwnedLiveTrigger(candidate.googleId, it.recordJson)
            if (flushed) clearLiveTrigger(candidate.googleId, it)
        }
        if (peekLiveTrigger(candidate.googleId) !== liveTrigger) {
            flushed = flushPendingLiveTrigger(candidate.googleId) && flushed
        }
        removeUnresolved(candidate.googleId)
        recordGoogleMessagesLinkEvent(STEP_KIND, "claimed", 0)
        return Attempt.Claimed(conversationId, if (flushed) recovery else RcsRecoveryResult.INCOMPLETE)
    }

    /** Ingests the record's reaction set. Returns true only when core published a changed set. A failure never aborts. */
    private fun ingestReactions(facts: RcsReactionFacts): Boolean {
        return runCatching {
            core.ingestReactions(facts.googleConversationId, facts.googleMessageId, facts.reactions, clock.nowMs())
        }.onFailure { recordGoogleMessagesLinkEvent("reaction", "ingest_failed", 0) }
            .getOrDefault(false)
    }

    private fun flushPendingLiveTrigger(googleId: String): Boolean {
        val pending = peekLiveTrigger(googleId) ?: return true
        if (!deliverOwnedLiveTrigger(googleId, pending.recordJson)) return false
        clearLiveTrigger(googleId, pending)
        return true
    }

    private fun clearProbeContinuation(googleId: String) = synchronized(cooldownLock) {
        probeContinuations.remove(googleId)
    }

    private fun saveProbeContinuation(candidate: Candidate, cursor: String, signals: JSONArray, seenCursors: Set<String>, generation: Long) {
        synchronized(cooldownLock) {
            if (cooldownGeneration != generation) return
            probeContinuations.remove(candidate.googleId)
            while (probeContinuations.size >= MAX_UNRESOLVED_MEMO) {
                val oldest = probeContinuations.keys.firstOrNull() ?: break
                probeContinuations.remove(oldest)
            }
            probeContinuations[candidate.googleId] = ProbeContinuation(candidate.lastMessageMs, cursor, copyJsonArray(signals), seenCursors.toSet())
        }
    }

    private fun copyJsonArray(source: JSONArray): JSONArray = JSONArray(source.toString())

    private fun isCooledDownLocked(candidate: Candidate, nowMs: Long): Boolean {
        val memo = unresolvedCooldown[candidate.googleId] ?: return false
        if (memo.number == candidate.number &&
            memo.lastMessageMs == candidate.lastMessageMs &&
            nowMs < memo.retryAfterMs
        ) {
            return true
        }
        unresolvedCooldown.remove(candidate.googleId)
        return false
    }

    private fun recordUnresolved(candidate: Candidate, generation: Long) {
        val retryAfterMs = clock.nowMs() + UNRESOLVED_COOLDOWN_MS
        synchronized(cooldownLock) {
            if (cooldownGeneration != generation) return
            unresolvedCooldown.remove(candidate.googleId)
            while (unresolvedCooldown.size >= MAX_UNRESOLVED_MEMO) {
                val oldest = unresolvedCooldown.keys.firstOrNull() ?: break
                unresolvedCooldown.remove(oldest)
            }
            unresolvedCooldown[candidate.googleId] = UnresolvedMemo(candidate.number, candidate.lastMessageMs, retryAfterMs)
        }
    }

    private fun removeUnresolved(googleId: String) = synchronized(cooldownLock) {
        unresolvedCooldown.remove(googleId)
    }

    private fun sweepConversation(googleId: String): RcsRecoveryResult =
        runCatching { sweep(googleId) }.getOrDefault(RcsRecoveryResult.ABORTED)

    private fun parseSnapshot(): JSONObject? = quietly { JSONObject(link.candidateSnapshot()) }
        ?.takeIf { it.optString("code") == "conversation_candidate_snapshot" && it.optBoolean("complete") }

    private fun eligibleCandidates(snapshot: JSONObject, target: String?): List<Candidate> {
        val values = snapshot.optJSONArray("conversations") ?: JSONArray()
        val ordered = (0 until values.length()).mapNotNull(values::optJSONObject).mapNotNull(::candidate)
            .sortedByDescending { it.lastMessageMs ?: Long.MIN_VALUE }
        if (target != null) return ordered.filter { it.googleId == target }
        return continuationGoogleId?.let { cursor ->
            val index = ordered.indexOfFirst { it.googleId == cursor }
            if (index >= 0) ordered.drop(index + 1) + ordered.take(index + 1) else ordered
        } ?: ordered
    }

    private fun candidate(value: JSONObject): Candidate? {
        val googleId = value.optString("google_conversation_id").takeIf(String::isNotEmpty) ?: return null
        if (value.optBoolean("group") || value.optString("classification") != "eligible") return null
        val participants = value.optJSONArray("participants") ?: return null
        val visible = (0 until participants.length()).mapNotNull(participants::optJSONObject)
            .filter { it.optBoolean("visible") && !it.optBoolean("self") }
        val number = visible.singleOrNull()?.optString("raw_number")?.takeIf(String::isNotEmpty) ?: return null
        return Candidate(googleId, number, value.optLong("last_message_ms").takeIf { it > 0 })
    }

    /** Returns the Go proof only. */
    private fun observe(googleId: String, snapshot: JSONObject, tuple: RcsNativeContextTuple, revision: ULong, route: RcsNativeRouteEvidence): String {
        val request = JSONObject()
            .put("google_conversation_id", googleId)
            .put("link_generation", tuple.linkGeneration.toLong())
            .put("session_generation", tuple.sessionGeneration.toLong())
            .put("context_revision", tuple.contextRevision.toLong())
            .put("mapping_revision", revision.toLong())
            .put("identity_region", route.identityRegion)
            .put("canonicalizer_revision", rcsCanonicalizerRevision().toInt())
            .put("carrier_binding", route.carrierBindingJson().put("is_current_default_sms", true).put("route_context_revision", tuple.contextRevision.toLong()).put("same_handset_evidence_id", snapshot.optString("pairing_evidence_id")))
        val response = JSONObject(link.observe(request.toString()))
        if (response.optString("code") != "ok") throw IllegalStateException("bootstrap_observation_refused")
        return response.getString("observation")
    }

    private fun claimJson(conversationId: String, googleId: String, revision: ULong, tuple: RcsNativeContextTuple, lifecycleGeneration: ULong) = JSONObject()
        .put("conversationId", conversationId).put("googleConversationId", googleId).put("mappingRevision", revision.toLong())
        .put("providerFloor", 0).put("expectedLifecycleGeneration", lifecycleGeneration.toLong())
        .put("expectedLinkGeneration", tuple.linkGeneration.toLong()).put("expectedSessionGeneration", tuple.sessionGeneration.toLong())
        .put("expectedContextRevision", tuple.contextRevision.toLong()).toString()

    private fun <T> quietly(block: () -> T): T? = try { block() } catch (_: Throwable) { null }

    /** Records which step stopped the run with a fixed code. No ids, numbers, or error text. */
    private fun transient(step: String): RcsBootstrapResult {
        recordGoogleMessagesLinkEvent(STEP_KIND, step, 0)
        return RcsBootstrapResult.TRANSIENT
    }

    private fun transientAttempt(step: String): Attempt {
        recordGoogleMessagesLinkEvent(STEP_KIND, step, 0)
        return Attempt.Transient
    }

    private data class Candidate(val googleId: String, val number: String, val lastMessageMs: Long?)
    private data class ProbeContinuation(val lastMessageMs: Long?, val cursor: String, val signals: JSONArray?, val seenCursors: Set<String>)

    private data class UnresolvedMemo(
        val number: String,
        val lastMessageMs: Long?,
        val retryAfterMs: Long,
    )

    internal companion object {
        private const val MAX_CANDIDATES = 40
        private const val STEP_KIND = "bootstrap"
        private const val REFUSAL_KIND = "bootstrap_refusal"
        internal const val UNRESOLVED_COOLDOWN_MS = 6L * 60L * 60L * 1000L
        internal const val MAX_UNRESOLVED_MEMO = 512
        internal const val MAX_CREATIONS_PER_RUN = 5
        private const val MAX_CREATE_PROBE_PAGES = 3
        private const val MAX_CREATE_PROBE_CURSORS = 32
        private const val MAX_CREATE_PROBE_SIGNALS = 64
        private const val MAX_CREATE_HISTORY_AGE_MS = 30L * 24L * 60L * 60L * 1000L

        private val PERMANENT_CREATE_REFUSALS = setOf(
            "invalid_identity",
            "participant_ambiguous",
            "self_chat_mismatch",
            "self_chat_unsupported",
            "mapping_conflict",
            "peppy_conversation_ambiguous",
            "peppy_conversation_uncertain",
        )
    }
}

private fun NativeRcsBootstrapResolution.shouldCooldown(): Boolean = when (this) {
    is NativeRcsBootstrapResolution.Missing,
    is NativeRcsBootstrapResolution.Unanchored,
    is NativeRcsBootstrapResolution.Ambiguous,
    is NativeRcsBootstrapResolution.InvalidIdentity,
    is NativeRcsBootstrapResolution.AlreadyMappedElsewhere,
    is NativeRcsBootstrapResolution.Dormant -> true
    is NativeRcsBootstrapResolution.Uncertain,
    is NativeRcsBootstrapResolution.Resolved,
    is NativeRcsBootstrapResolution.Create,
    is NativeRcsBootstrapResolution.Deferred -> false
}

private fun NativeRcsBootstrapResolution.diagnosticCode(): String = when (this) {
    is NativeRcsBootstrapResolution.Missing -> "unresolved_missing"
    is NativeRcsBootstrapResolution.Ambiguous -> "unresolved_ambiguous"
    is NativeRcsBootstrapResolution.Uncertain -> "unresolved_uncertain"
    is NativeRcsBootstrapResolution.InvalidIdentity -> "unresolved_invalid_identity"
    is NativeRcsBootstrapResolution.AlreadyMappedElsewhere -> "unresolved_mapped_elsewhere"
    is NativeRcsBootstrapResolution.Unanchored -> "unresolved_unanchored"
    is NativeRcsBootstrapResolution.Deferred -> "unresolved_deferred"
    is NativeRcsBootstrapResolution.Dormant -> "unresolved_dormant"
    is NativeRcsBootstrapResolution.Resolved -> error("resolved bootstrap resolution has no diagnostic code")
    is NativeRcsBootstrapResolution.Create -> error("create bootstrap resolution has no unresolved diagnostic code")
}

/** Per-candidate outcome. Refused is a terminal decision; Transient is retried on a later trigger. */
private sealed interface Attempt {
    data class Claimed(val conversationId: String, val recovery: RcsRecoveryResult) : Attempt
    object Transient : Attempt
}

private fun RcsRecoveryResult.toBootstrapResult() =
    if (this == RcsRecoveryResult.COMPLETE) RcsBootstrapResult.COMPLETE else RcsBootstrapResult.TRANSIENT

private fun Attempt.toBootstrapResult(): RcsBootstrapResult = when (this) {
    is Attempt.Claimed -> recovery.toBootstrapResult()
    Attempt.Transient -> RcsBootstrapResult.TRANSIENT
}

private class GeneratedRcsBootstrapCorePort(client: NativeClient?) : RcsBootstrapCorePort {
    private val client = requireNotNull(client)
    override fun ownedGoogleIds() = client.gatewayRcsLinkOwnedConversations().map { it.googleConversationId }.toSet()
    override fun resolve(candidates: List<Pair<String, String>>) = gatewayResolveRcsBootstrapConversations(client, JSONArray().apply {
        candidates.forEach { (identity, googleId) -> put(JSONObject().put("participantIdentity", identity).put("googleConversationId", googleId)) }
    }.toString())
    override fun resolveCandidates(candidates: List<BootstrapCandidateInput>, nowMs: Long) = gatewayResolveRcsBootstrapCandidates(client, JSONArray().apply {
        candidates.forEach { candidate ->
            put(JSONObject().put("participantIdentity", candidate.participantIdentity).put("googleConversationId", candidate.googleConversationId).apply {
                candidate.lastMessageMs?.let { put("lastMessageMs", it) }
                candidate.liveTriggerSentAtMs?.let { put("liveTriggerSentAtMs", it) }
            })
        }
    }.toString(), nowMs)
    override fun tuple(snapshot: JSONObject) = gatewayNextRcsContextTuple(client, snapshot.optString("run_incarnation"), snapshot.optLong("generation").toULong(), snapshot.optLong("stream_epoch").toULong(), snapshot.optString("pairing_evidence_id")).let { RcsNativeContextTuple(it.linkGeneration, it.sessionGeneration, it.contextRevision) }
    override fun revision(conversationId: String) = gatewayNextRcsMappingRevision(client, conversationId)
    override fun lifecycleGeneration() = client.gatewayRcsLinkLifecycleGeneration()
    override fun verify(observation: String, nowMs: Long) = gatewayVerifyRcsMappingVerdict(client, observation, nowMs)
    override fun claim(json: String) = client.gatewayClaimRcsLinkOwnershipJson(json).outcome
    override fun createAndClaim(requestJson: String, nowMs: Long) = gatewayCreateAndClaimRcsConversationJson(client, requestJson, nowMs)
    override fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long) =
        client.ingestRcsMessageReactions(googleConversationId, googleMessageId, reactions, observedAtMs)
}
