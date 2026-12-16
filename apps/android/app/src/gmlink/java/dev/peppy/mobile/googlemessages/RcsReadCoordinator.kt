package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeRcsReadAttemptDecision
import uniffi.peppy_mobile_bindings.NativeRcsReadOutcome

/** Phone-side read core operations; the production adapter wraps one generated `NativeClient` for the whole pass. */
internal interface RcsReadCore {
    fun pending(nowMs: Long): List<String>
    fun begin(googleConversationId: String, nowMs: Long): NativeRcsReadAttemptDecision
    fun finish(googleConversationId: String, attemptToken: Long, outcome: NativeRcsReadOutcome)
}

/**
 * Go read boundary. [markConversationRead] returns the raw reply once the bridge call was entered, or null when the
 * captured link refused the call before entering it.
 */
internal interface RcsReadGo {
    fun ownerGeneration(): Long
    fun isCurrent(): Boolean
    fun markConversationRead(requestJson: String): String?
}

/**
 * Serialized outbound read sync. Each pending Google conversation runs begin, then one Go mark, then finish. The owner
 * generation is read once per batch, before any begin. The batch stops at the first busy, unavailable, or unknown
 * outcome, so the shared send executor never waits on repeated calls.
 */
internal class RcsReadCoordinator(
    private val go: RcsReadGo,
    private val core: RcsReadCore,
    private val permitted: () -> Boolean,
    private val nowMs: () -> Long = { System.currentTimeMillis() },
) {
    private val draining = AtomicBoolean(false)

    /** Processes the pending batch once. A call while a drain runs returns at once. */
    fun drain() {
        if (!draining.compareAndSet(false, true)) return
        try {
            drainBatch()
        } finally {
            draining.set(false)
        }
    }

    private fun drainBatch() {
        if (!permitted()) return
        val generation = go.ownerGeneration()
        if (generation <= 0 || !currentOrFalse()) return
        val ids = try {
            core.pending(nowMs())
        } catch (failure: Exception) {
            preserveInterruption(failure)
            return
        }
        for (id in ids) {
            val decision = try {
                core.begin(id, nowMs())
            } catch (failure: Exception) {
                preserveInterruption(failure)
                return
            }
            when (decision) {
                NativeRcsReadAttemptDecision.Wait -> Unit
                NativeRcsReadAttemptDecision.Dropped -> recordGoogleMessagesLinkEvent(KIND, "dropped", 0L)
                is NativeRcsReadAttemptDecision.Permit -> if (!attempt(decision, generation)) return
            }
        }
    }

    /** Finishes the permit exactly once on every path. Returns false when the batch must stop. */
    private fun attempt(permit: NativeRcsReadAttemptDecision.Permit, generation: Long): Boolean {
        val outcome = markRead(permit, generation)
        try {
            core.finish(permit.googleConversationId, permit.attemptToken, outcome)
        } catch (failure: Exception) {
            preserveInterruption(failure)
            return false
        }
        recordGoogleMessagesLinkEvent(KIND, REASONS.getValue(outcome), 0L)
        return outcome !in STOPPING_OUTCOMES
    }

    /**
     * Failures before the bridge call is entered are unavailable: the request could not be built, or the lease was not
     * current, or Go refused the captured call. Once the call is entered, a throw or an unreadable reply is unknown.
     */
    private fun markRead(permit: NativeRcsReadAttemptDecision.Permit, generation: Long): NativeRcsReadOutcome {
        val request = try {
            JSONObject()
                .put("google_conversation_id", permit.googleConversationId)
                .put("accepted_latest_ids", JSONArray(permit.acceptedLatestIds))
                .put("owner_generation", generation)
                .toString()
        } catch (failure: Exception) {
            preserveInterruption(failure)
            return NativeRcsReadOutcome.UNAVAILABLE
        }
        if (!currentOrFalse()) return NativeRcsReadOutcome.UNAVAILABLE
        val reply = try {
            go.markConversationRead(request)
        } catch (failure: Exception) {
            preserveInterruption(failure)
            return NativeRcsReadOutcome.OUTCOME_UNKNOWN
        }
        if (reply == null) return NativeRcsReadOutcome.UNAVAILABLE
        return CODE_OUTCOMES[codeOf(reply)] ?: NativeRcsReadOutcome.OUTCOME_UNKNOWN
    }

    private fun currentOrFalse(): Boolean = try {
        go.isCurrent()
    } catch (failure: Exception) {
        preserveInterruption(failure)
        false
    }

    private fun codeOf(reply: String): String = try {
        JSONObject(reply).optString("code")
    } catch (_: JSONException) {
        ""
    }

    private companion object {
        const val KIND = "read"

        val CODE_OUTCOMES = mapOf(
            "marked" to NativeRcsReadOutcome.MARKED,
            "already_read" to NativeRcsReadOutcome.ALREADY_READ,
            "not_latest" to NativeRcsReadOutcome.NOT_LATEST,
            "not_latest_from_me" to NativeRcsReadOutcome.NOT_LATEST_FROM_ME,
            "rejected" to NativeRcsReadOutcome.REJECTED,
            "busy" to NativeRcsReadOutcome.BUSY,
            "unavailable" to NativeRcsReadOutcome.UNAVAILABLE,
            "outcome_unknown" to NativeRcsReadOutcome.OUTCOME_UNKNOWN,
        )
        /** The reason number recorded for each outcome; every outcome has exactly one code. */
        val REASONS = CODE_OUTCOMES.entries.associate { (code, outcome) -> outcome to code }
        val STOPPING_OUTCOMES = setOf(
            NativeRcsReadOutcome.BUSY,
            NativeRcsReadOutcome.UNAVAILABLE,
            NativeRcsReadOutcome.OUTCOME_UNKNOWN,
        )
    }
}

/**
 * The read pass candidates. The host gate is checked first, and core is asked only when it passes, because listing
 * pending effects is not a read-only probe.
 */
internal fun <E, T> rcsReadPassCandidates(permitted: () -> Boolean, pending: () -> List<E>, token: T): List<T> {
    if (!permitted()) return emptyList()
    return if (pending().isEmpty()) emptyList() else listOf(token)
}

private fun preserveInterruption(failure: Throwable) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
}

/** Production core port over the one generated client the pass opened. A missing client means no attempt can be made. */
internal class RcsReadCoreAdapter(private val client: NativeClient?) : RcsReadCore {
    override fun pending(nowMs: Long): List<String> =
        client?.pendingRcsReadEffects(nowMs, PENDING_LIMIT)?.map { it.googleConversationId }.orEmpty()

    override fun begin(googleConversationId: String, nowMs: Long): NativeRcsReadAttemptDecision {
        val native = client ?: throw IllegalStateException("read_client_unavailable")
        return native.beginRcsReadAttempt(googleConversationId, nowMs)
    }

    override fun finish(googleConversationId: String, attemptToken: Long, outcome: NativeRcsReadOutcome) {
        val native = client ?: throw IllegalStateException("read_client_unavailable")
        native.finishRcsReadAttempt(googleConversationId, attemptToken, outcome)
    }

    private companion object {
        const val PENDING_LIMIT = 16u
    }
}

/**
 * Production Go port. Every call runs on the captured lease. A lease that is no longer current never enters the
 * bridge, so the call returns null.
 */
internal class RcsReadGoAdapter(private val lease: LinkHandleLease) : RcsReadGo {
    override fun ownerGeneration(): Long = LinkRuntime.withCapturedLinkOperation(lease) { it.ownerGeneration() } ?: 0L

    override fun isCurrent(): Boolean = LinkRuntime.ownsObservationLease(lease)

    override fun markConversationRead(requestJson: String): String? =
        LinkRuntime.withCapturedLinkOperation(lease) { it.markConversationRead(requestJson) }
}
