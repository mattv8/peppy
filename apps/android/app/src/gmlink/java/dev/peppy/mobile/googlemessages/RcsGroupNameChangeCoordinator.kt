package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeOutcome
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeRefusal

/** Phone-side group-rename core operations; the production adapter wraps the generated `NativeClient`. */
internal interface RcsGroupNameChangeCore {
    /** Settles attempts a previous process left in flight, so they record their Unknown outcome before any new job. */
    fun settleInterrupted()
    /** Listed jobs may be unrunnable and carry empty fields; a decision from [begin] carries the job to run. */
    fun pendingJobs(): List<NativeGroupNameChangeJob>
    fun begin(requestId: String): NativeGroupNameChangeAttemptDecision
    fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?)
}

/** Go group-rename boundary. Each call returns the Go reply code; a thrown exception means no reply was read. */
internal interface RcsGroupNameChangeGo {
    fun ownerGeneration(): Long
    fun isCurrent(): Boolean
    fun prepare(requestJson: String): String

    /** [onEntry] runs inside the captured lease right before the commit is dispatched; it never runs when the lease was lost first. */
    fun commit(requestJson: String, onEntry: () -> Unit): String
}

/**
 * Process-wide latch for the one gateway upload that surfaces results a previous process settled. The first completed
 * drain or the first startup settlement trips it, whichever comes first; later calls request nothing.
 */
internal class GroupNameUploadLatch {
    private val tripped = AtomicBoolean(false)

    val isTripped: Boolean get() = tripped.get()

    /** True for the one caller that trips the latch; the caller then owes the upload. */
    fun claim(): Boolean = tripped.compareAndSet(false, true)

    fun trip(request: () -> Unit) {
        if (claim()) request()
    }
}

/**
 * Settles interrupted rename attempts on service startup, without a link lease: an attempt the previous process left
 * in flight records Unknown here, so the one-per-process upload can surface it even while the link is offline.
 * Returns false, after recording the failure, when settlement threw.
 */
internal fun settleInterruptedGroupNameChangesOnStartup(
    core: RcsGroupNameChangeCore,
    uploadLatch: GroupNameUploadLatch,
    requestUpload: () -> Unit,
): Boolean {
    try {
        core.settleInterrupted()
    } catch (failure: Exception) {
        keepInterrupt(failure)
        recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "settle_failed", 0L)
        return false
    }
    uploadLatch.trip(requestUpload)
    return true
}

/**
 * Serialized coordinator for in-place group renames. Each job runs begin, then Go prepare, then Go commit; core records
 * exactly one outcome per begun attempt. A rename fences no send, so a completed rename reconciles from the cached
 * candidate snapshot only: it never runs a full index scan.
 */
internal class RcsGroupNameChangeCoordinator(
    private val go: RcsGroupNameChangeGo,
    private val core: RcsGroupNameChangeCore,
    /** Ingests the cached candidate snapshot, under the captured link lease; never a full index scan. */
    private val reconcileSnapshot: () -> Unit,
    /** Requests a gateway upload: per drain that enqueued a result (a refusal or a recorded outcome), and once per process. */
    private val requestUpload: () -> Unit = {},
    /** Process-wide: the first completed drain or the first startup settlement trips the one-per-process upload. */
    private val uploadLatch: GroupNameUploadLatch = GroupNameUploadLatch(),
    /** False once the service has stopped or the thread is interrupted: no further attempt begins. */
    private val shouldContinue: () -> Boolean = { true },
) {
    private val draining = AtomicBoolean(false)

    /**
     * Processes every pending job once. A call while a drain runs returns at once. Returns true when settlement and
     * discovery completed and the drain was not stopped before its first job.
     */
    fun drain(): Boolean {
        if (!draining.compareAndSet(false, true)) return false
        try {
            // Settlement comes first, so an interrupted attempt settles even when no new job is listed.
            try {
                core.settleInterrupted()
            } catch (failure: Exception) {
                keepInterrupt(failure)
                recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "settle_failed", 0L)
                return false
            }
            // Failed discovery leaves pending jobs unknown, so it neither claims the recovery upload nor counts as a completed drain.
            val jobs = try {
                core.pendingJobs()
            } catch (failure: Exception) {
                keepInterrupt(failure)
                recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "pending_failed", 0L)
                return false
            }
            if (stopping()) return false
            val recovery = uploadLatch.claim()
            var resultEnqueued = false
            for (job in jobs) {
                if (stopping()) break
                if (attempt(job)) resultEnqueued = true
            }
            // One request covers both a recorded result and the recovery.
            if (resultEnqueued || recovery) requestUpload()
            return true
        } finally {
            draining.set(false)
        }
    }

    /** A stopped service or an interrupted thread begins nothing further; an attempt already in flight still records. */
    private fun stopping(): Boolean = !shouldContinue() || Thread.currentThread().isInterrupted

    /** Returns true only when core enqueued a result for this job: a refusal, or an outcome that recorded. */
    private fun attempt(listed: NativeGroupNameChangeJob): Boolean {
        val decision = try {
            core.begin(listed.requestId)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            // If core committed the attempt before this call threw, the rename stays unsettled until the next process
            // settles it. That fails closed: no retry, no guessed outcome.
            recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "begin_failed", 0L)
            return false
        }
        return when (decision) {
            // The permit's job is the one to run: a listed job may carry empty fields.
            is NativeGroupNameChangeAttemptDecision.Proceed -> perform(decision.job)
            // Core already recorded the refusal and its result; nothing more is written here.
            is NativeGroupNameChangeAttemptDecision.Refused -> {
                recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "refused", 0L)
                true
            }
            NativeGroupNameChangeAttemptDecision.NotPending -> false
        }
    }

    /** Returns true only when core recorded this attempt's outcome, which is when a result exists to upload. */
    private fun perform(job: NativeGroupNameChangeJob): Boolean {
        var commitEntered = false
        var finish: Finish? = null
        var recorded = false
        try {
            finish = decide(job) { commitEntered = true }
        } catch (failure: Exception) {
            keepInterrupt(failure)
        } finally {
            // Every begun attempt is recorded, even when deciding threw: unknown only once the commit was entered.
            val decided = finish ?: unfinished(commitEntered)
            recorded = settle(job.requestId, decided)
            if (decided.outcome == NativeGroupNameChangeOutcome.DONE) reconcileAfterDone()
        }
        return recorded
    }

    /** Ingests the cached snapshot after a done rename. Its failure changes no recorded outcome. */
    private fun reconcileAfterDone() {
        try {
            reconcileSnapshot()
        } catch (failure: Exception) {
            keepInterrupt(failure)
        }
    }

    /** Decides the attempt. [onCommitEntry] runs when the Go commit is dispatched on the captured lease. */
    private fun decide(job: NativeGroupNameChangeJob, onCommitEntry: () -> Unit): Finish {
        val generation = go.ownerGeneration()
        if (generation <= 0 || !go.isCurrent()) return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "owner_not_current")
        val request = JSONObject()
            .put("request_id", job.requestId)
            .put("google_conversation_id", job.googleConversationId)
            .put("name", job.name)
            .put("owner_generation", generation)
            .toString()

        val prepared = try {
            go.prepare(request)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "prepare_failed")
        }
        when (prepared) {
            "prepared" -> Unit
            "busy" -> return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.BUSY, "prepare_busy")
            else -> return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.REJECTED, "prepare_refused")
        }
        if (!go.isCurrent()) return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "owner_changed")

        // The commit is the single dispatch point. Only an entered commit can end unknown; a lost lease never enters.
        var entered = false
        val committed = try {
            go.commit(request) {
                entered = true
                onCommitEntry()
            }
        } catch (failure: Exception) {
            keepInterrupt(failure)
            return if (entered) Finish(NativeGroupNameChangeOutcome.UNKNOWN, null, "commit_failed")
            else Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "commit_not_entered")
        }
        if (!entered) return Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "commit_not_entered")
        return when (committed) {
            "done" -> Finish(NativeGroupNameChangeOutcome.DONE, null, "done")
            "rejected" -> Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.REJECTED, "commit_rejected")
            "expired" -> Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.EXPIRED, "commit_expired")
            else -> Finish(NativeGroupNameChangeOutcome.UNKNOWN, null, "outcome_unknown")
        }
    }

    private fun unfinished(commitEntered: Boolean): Finish =
        if (commitEntered) Finish(NativeGroupNameChangeOutcome.UNKNOWN, null, "commit_failed")
        else Finish(NativeGroupNameChangeOutcome.NOT_DONE, NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, "attempt_failed")

    /** Returns true when core recorded the outcome. */
    private fun settle(requestId: String, finish: Finish): Boolean {
        try {
            core.recordOutcome(requestId, finish.outcome, finish.reason)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, "record_failed", 0L)
            return false
        }
        recordGoogleMessagesLinkEvent(GROUP_NAME_KIND, finish.code, 0L)
        return true
    }

    private data class Finish(
        val outcome: NativeGroupNameChangeOutcome,
        val reason: NativeGroupNameChangeRefusal?,
        val code: String,
    )
}

/**
 * The core for one pass. The opener is called once; settlement, discovery, begin and record all go to that same client,
 * so an outcome is written to the gateway that issued the permit even if the enrolment is replaced mid-pass. Null when
 * no client is open: the pass does not start.
 */
internal fun pinnedGroupNameChangeCore(open: () -> NativeClientInterface?): RcsGroupNameChangeCoreAdapter? {
    val client = open() ?: return null
    return RcsGroupNameChangeCoreAdapter { client }
}

/** Production core port over the generated gateway client. Missing client means no attempt can be made or settled. */
internal class RcsGroupNameChangeCoreAdapter(private val client: () -> NativeClientInterface?) : RcsGroupNameChangeCore {
    // Fails when the client is absent: an empty ledger here would read as a settled discovery.
    override fun settleInterrupted() {
        client()?.settleInterruptedGroupNameChangeAttempts() ?: throw IllegalStateException("group_name_client_unavailable")
    }

    override fun pendingJobs(): List<NativeGroupNameChangeJob> =
        client()?.pendingGroupNameChangeJobs() ?: throw IllegalStateException("group_name_client_unavailable")

    override fun begin(requestId: String): NativeGroupNameChangeAttemptDecision =
        client()?.beginGroupNameChangeAttempt(requestId) ?: throw IllegalStateException("group_name_client_unavailable")

    override fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?) {
        client()?.recordGroupNameChangeOutcome(requestId, outcome, reason) ?: throw IllegalStateException("group_name_client_unavailable")
    }
}

/**
 * Production Go port. Every call runs on the captured lease, or fails closed when that owner is no longer current.
 * The seams let tests replace the lease capture, ownership and generation; production uses [LinkRuntime].
 */
internal class RcsGroupNameChangeGoAdapter(
    private val lease: LinkHandleLease,
    /** Runs [operation] on the captured handle, or returns null without running it when the lease no longer owns it. */
    private val captured: (LinkHandleLease, (LinkHandle) -> String) -> String? =
        { owned, operation -> LinkRuntime.withCapturedLinkOperation(owned, operation) },
    private val owns: (LinkHandleLease) -> Boolean = { LinkRuntime.ownsObservationLease(it) },
    private val generation: (LinkHandleLease) -> Long? = { owned -> LinkRuntime.withCapturedLinkOperation(owned) { it.ownerGeneration() } },
) : RcsGroupNameChangeGo {
    override fun ownerGeneration(): Long = generation(lease) ?: 0L

    override fun isCurrent(): Boolean = owns(lease)

    override fun prepare(requestJson: String): String =
        replyCode(captured(lease) { it.prepareGroupRename(requestJson) })

    override fun commit(requestJson: String, onEntry: () -> Unit): String =
        replyCode(captured(lease) { handle ->
            onEntry()
            handle.commitPreparedGroupRename(requestJson)
        })

    /** A reply without a parseable `code` field is treated as no reply: prepare refuses, commit is unknown. */
    private fun replyCode(reply: String?): String = reply
        ?.let { runCatching { JSONObject(it).optString("code") }.getOrNull() }
        .orEmpty()
}

private const val GROUP_NAME_KIND = "group_name"

private fun keepInterrupt(failure: Throwable) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
}
