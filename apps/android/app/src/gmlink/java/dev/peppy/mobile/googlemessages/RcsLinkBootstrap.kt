package dev.peppy.mobile.googlemessages

import android.content.Context
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import dev.peppy.mobile.gateway.NativeGateway
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONArray
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeRcsBootstrapResolution
import uniffi.peppy_mobile_bindings.NativeRcsLinkOwnershipClaimOutcome
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerification
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict
import uniffi.peppy_mobile_bindings.gatewayNextRcsContextTuple
import uniffi.peppy_mobile_bindings.gatewayNextRcsMappingRevision
import uniffi.peppy_mobile_bindings.gatewayResolveRcsBootstrapConversations
import uniffi.peppy_mobile_bindings.gatewayVerifyRcsMappingVerdict
import uniffi.peppy_mobile_bindings.rcsCanonicalizerRevision

internal interface RcsBootstrapCorePort {
    fun ownedGoogleIds(): Set<String>
    fun resolve(candidates: List<Pair<String, String>>): List<NativeRcsBootstrapResolution>
    fun tuple(snapshot: JSONObject): RcsNativeContextTuple
    fun revision(conversationId: String): ULong
    fun lifecycleGeneration(): ULong?
    fun verify(observation: String, nowMs: Long): NativeRcsMappingVerdict
    fun claim(json: String): NativeRcsLinkOwnershipClaimOutcome
}

internal interface RcsBootstrapLinkPort {
    fun candidateSnapshot(): String
    fun observe(request: String): String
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
) {
    private var continuationGoogleId: String? = null
    private val cooldownLock = Any()
    private val unresolvedCooldown = LinkedHashMap<String, UnresolvedMemo>()
    private var cooldownGeneration = 0L

    fun invalidateUnresolvedCache() = synchronized(cooldownLock) {
        unresolvedCooldown.clear()
        cooldownGeneration += 1
    }

    constructor(context: Context, lease: LinkHandleLease, current: () -> Boolean = { true }) : this(
        GeneratedRcsBootstrapCorePort(NativeGateway.open(context.applicationContext)),
        object : RcsBootstrapLinkPort {
            override fun candidateSnapshot() = lease.handle.conversationCandidateSnapshot()
            override fun observe(request: String) = lease.handle.bootstrapRcsObservation(request)
        },
        RcsNativeAndroidRouteReader(context, RcsNativeClock(System::currentTimeMillis)),
        publish = { ids ->
            NativeGateway.open(context.applicationContext)?.let { client ->
                RcsEligibilityPublisher(GeneratedRcsEligibilityPublisherPort(client), current).publish(ids)
            }
        },
        sweep = { googleId -> LinkRuntime.resumeRcsReceiveConversation(lease, googleId, AtomicBoolean()) },
        current = current,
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
            return sweepConversation(targetGoogleId).toBootstrapResult()
        }
        val candidates = eligibleCandidates(snapshot, targetGoogleId)
        if (targetGoogleId != null && candidates.isEmpty()) return RcsBootstrapResult.TRANSIENT
        val claimed = mutableListOf<String>()
        var transient = false
        var attempted = 0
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
        if (attemptedCandidates.isNotEmpty()) {
            val resolutions = quietly { core.resolve(attemptedCandidates.map { it.number to it.googleId }) }
                ?: return transient("resolve_failed")
            for ((candidate, resolution) in attemptedCandidates.zip(resolutions)) {
                if (!current()) {
                    if (targetGoogleId == null) recordGoogleMessagesLinkEvent(STEP_KIND, "stopped", 0)
                    return RcsBootstrapResult.STOPPED
                }
                if (attempted == MAX_CANDIDATES) break
                attempted += 1
                continuationGoogleId = candidate.googleId
                val outcome = attempt(candidate, resolution, snapshot, lifecycleGeneration, resolveGeneration, targetGoogleId == null)
                val result = outcome.toBootstrapResult()
                if (result == RcsBootstrapResult.TRANSIENT) transient = true
                if (targetGoogleId != null) targetResult = result
                if (outcome is Attempt.Claimed) claimed += outcome.conversationId
            }
        }
        if (claimed.isNotEmpty()) publish(claimed)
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
    ): Attempt {
        val conversationId = (resolution as? NativeRcsBootstrapResolution.Resolved)?.conversationId ?: run {
            if (untargeted && resolution.shouldCooldown()) recordUnresolved(candidate, resolveGeneration)
            return transientAttempt(resolution.diagnosticCode())
        }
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
        removeUnresolved(candidate.googleId)
        recordGoogleMessagesLinkEvent(STEP_KIND, "claimed", 0)
        return Attempt.Claimed(conversationId, sweepConversation(candidate.googleId))
    }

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
    }
}

private fun NativeRcsBootstrapResolution.shouldCooldown(): Boolean = when (this) {
    is NativeRcsBootstrapResolution.Missing,
    is NativeRcsBootstrapResolution.Unanchored,
    is NativeRcsBootstrapResolution.Ambiguous,
    is NativeRcsBootstrapResolution.InvalidIdentity,
    is NativeRcsBootstrapResolution.AlreadyMappedElsewhere -> true
    is NativeRcsBootstrapResolution.Uncertain,
    is NativeRcsBootstrapResolution.Resolved -> false
}

private fun NativeRcsBootstrapResolution.diagnosticCode(): String = when (this) {
    is NativeRcsBootstrapResolution.Missing -> "unresolved_missing"
    is NativeRcsBootstrapResolution.Ambiguous -> "unresolved_ambiguous"
    is NativeRcsBootstrapResolution.Uncertain -> "unresolved_uncertain"
    is NativeRcsBootstrapResolution.InvalidIdentity -> "unresolved_invalid_identity"
    is NativeRcsBootstrapResolution.AlreadyMappedElsewhere -> "unresolved_mapped_elsewhere"
    is NativeRcsBootstrapResolution.Unanchored -> "unresolved_unanchored"
    is NativeRcsBootstrapResolution.Resolved -> error("resolved bootstrap resolution has no diagnostic code")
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
    override fun tuple(snapshot: JSONObject) = gatewayNextRcsContextTuple(client, snapshot.optString("run_incarnation"), snapshot.optLong("generation").toULong(), snapshot.optLong("stream_epoch").toULong(), snapshot.optString("pairing_evidence_id")).let { RcsNativeContextTuple(it.linkGeneration, it.sessionGeneration, it.contextRevision) }
    override fun revision(conversationId: String) = gatewayNextRcsMappingRevision(client, conversationId)
    override fun lifecycleGeneration() = client.gatewayRcsLinkLifecycleGeneration()
    override fun verify(observation: String, nowMs: Long) = gatewayVerifyRcsMappingVerdict(client, observation, nowMs)
    override fun claim(json: String) = client.gatewayClaimRcsLinkOwnershipJson(json).outcome
}
