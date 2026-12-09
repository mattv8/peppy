package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAction
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeOutcome
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeRefusal

/** The fence ledger: a marker is read before a full index scan, and fences release against it afterwards. */
internal interface RcsGroupFenceCore {
    /** Zero means nothing is releasable; the core writes nothing then. */
    fun beginRefresh(): ULong
    fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt
}

/** Phone-side member-change core operations; the production adapter wraps the generated `NativeClient`. */
internal interface RcsGroupMemberChangeCore : RcsGroupFenceCore {
    /** Listed jobs may be unrunnable and carry empty fields; a decision from [begin] carries the job to run. */
    fun pendingJobs(): List<NativeGroupMemberChangeJob>
    fun begin(requestId: String): NativeGroupMemberChangeAttemptDecision
    fun recordOutcome(requestId: String, outcome: NativeGroupMemberChangeOutcome, reason: NativeGroupMemberChangeRefusal?)
}

/** Go member-change boundary. Each call returns the Go reply code; a thrown exception means no reply was read. */
internal interface RcsGroupMemberChangeGo {
    fun ownerGeneration(): Long
    fun isCurrent(): Boolean
    fun prepare(requestJson: String): String

    /** [onEntry] runs inside the captured lease right before the commit is dispatched; it never runs when the lease was lost first. */
    fun commit(requestJson: String, onEntry: () -> Unit): String
}

/**
 * One index scan. [indexReady] is a usable index; [ingested] means its candidate snapshot reached core; [snapshotToken]
 * is set only when this scan was a full rescan whose snapshot was ingested, the only proof that releases fences.
 */
internal data class RcsGroupScan(val indexReady: Boolean, val ingested: Boolean, val snapshotToken: String?)

/** Explicit proof of a full rescan: `code` is ok and `index` is scanned. A missing or unfamiliar value proves nothing. */
internal fun indexScanProvesSnapshot(response: String): Boolean {
    val json = runCatching { JSONObject(response) }.getOrNull() ?: return false
    return json.optString("code") == "ok" && json.optString("index") == "scanned"
}

/**
 * Process-wide latch for the one gateway upload that surfaces results a previous process settled. Either the first
 * completed drain or the first refresh-marker read trips it, whichever comes first; later calls request nothing.
 */
internal class GroupMemberUploadLatch {
    private val tripped = AtomicBoolean(false)

    val isTripped: Boolean get() = tripped.get()

    /** True for the one caller that trips the latch; the caller then owes the upload. */
    fun claim(): Boolean = tripped.compareAndSet(false, true)

    fun trip(request: () -> Unit) {
        if (claim()) request()
    }
}

/**
 * Readiness index path. Every pass reads the marker before its scan; the core returns zero without writing when
 * nothing is releasable, so the common pass writes nothing. The process has one forced full refresh for a releasable
 * fence: the first pass that finds one takes it. Later passes call `ensure`, and only an explicit ingested `scanned`
 * result can release; a reused or adopted result has no snapshot token, so nothing is released.
 */
internal class FenceReadinessPolicy {
    private val forcedScanSpent = AtomicBoolean(false)

    fun scan(
        core: RcsGroupFenceCore,
        onMarkerRead: () -> Unit,
        fullScan: () -> RcsGroupScan,
        ensure: () -> RcsGroupScan,
        wakeSends: () -> Unit,
    ): RcsGroupScan {
        val marker = readFenceMarker(core, onMarkerRead) ?: return ensure()
        val result = if (forcedScanSpent.compareAndSet(false, true)) fullScan() else ensure()
        releaseFencesAfterScan(core, marker, result, wakeSends)
        return result
    }
}

/**
 * Reads the ordering marker before a scan starts. Zero, or a failed read, returns null: no release may follow.
 * The core settles previous-session attempts before it answers, so a marker never precedes that settlement.
 * [onMarkerRead] runs only after a successful read, so a failed read never spends the recovery upload.
 */
internal fun readFenceMarker(core: RcsGroupFenceCore, onMarkerRead: () -> Unit = {}): ULong? {
    val marker = try {
        core.beginRefresh()
    } catch (failure: Exception) {
        keepInterrupt(failure)
        recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "refresh_marker_failed", 0L)
        return null
    }
    // Only a read that returned settled previous-process attempts, so only it may claim the recovery upload.
    onMarkerRead()
    return marker.takeIf { it != 0uL }
}

/**
 * Releases fences proved by a scan that began after [marker] was read. Nothing is released without a marker or a
 * scan that proved its snapshot. A wake follows only a release that changed something.
 */
internal fun releaseFencesAfterScan(core: RcsGroupFenceCore, marker: ULong?, result: RcsGroupScan, wakeSends: () -> Unit) {
    val token = result.snapshotToken ?: return
    if (marker == null) return
    val released = try {
        core.releaseFences(marker, token)
    } catch (failure: Exception) {
        keepInterrupt(failure)
        recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "release_failed", 0L)
        return
    }
    if (released > 0u) {
        recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "fences_released", 0L)
        runCatching { wakeSends() }
    }
}

/** Marker, then [scan], then release. Used where the scan is always a full refresh. */
internal fun runFenceReleasingScan(
    core: RcsGroupFenceCore,
    scan: () -> RcsGroupScan,
    wakeSends: () -> Unit,
    onMarkerRead: () -> Unit = {},
): RcsGroupScan {
    val marker = readFenceMarker(core, onMarkerRead)
    val result = scan()
    releaseFencesAfterScan(core, marker, result, wakeSends)
    return result
}

/**
 * Serialized coordinator for in-place group member changes. Each job runs begin, then Go prepare, then Go commit;
 * core records exactly one outcome per begun attempt. After a commit was entered, a fenced refresh runs once the
 * outcome is recorded, so the ordering marker sits after the commit.
 */
internal class RcsGroupMemberChangeCoordinator(
    private val go: RcsGroupMemberChangeGo,
    private val core: RcsGroupMemberChangeCore,
    /** A full index rescan with candidate ingest; the service supplies it under the captured link lease. */
    private val scan: () -> RcsGroupScan,
    private val wakeSends: () -> Unit,
    /** Requests a gateway upload: per drain that enqueued a result (a refusal or a recorded outcome), and once per process. */
    private val requestUpload: () -> Unit = {},
    /** Process-wide: the first completed drain or the first refresh-marker read trips the one-per-process upload. */
    private val uploadLatch: GroupMemberUploadLatch = GroupMemberUploadLatch(),
    /** False once the service has stopped or the thread is interrupted: no further attempt begins. */
    private val shouldContinue: () -> Boolean = { true },
) {
    private val draining = AtomicBoolean(false)

    /** Processes every pending job once. A call while a drain runs returns at once; the running drain is the one that proceeds. */
    /**
     * Returns true when discovery settled and the drain was not stopped before its first job, the condition under which
     * the caller may treat the process's first pass as done.
     */
    fun drain(): Boolean {
        if (!draining.compareAndSet(false, true)) return false
        try {
            // A failed discovery settles nothing, so it neither claims the recovery upload nor counts as a first pass.
            val jobs = try {
                core.pendingJobs()
            } catch (failure: Exception) {
                keepInterrupt(failure)
                recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "pending_failed", 0L)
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
    private fun attempt(listed: NativeGroupMemberChangeJob): Boolean {
        val decision = try {
            core.begin(listed.requestId)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            // If core committed the attempt before this call threw, the conversation stays fenced until the next
            // process settles it. That fails closed: no retry, no guessed outcome.
            recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "begin_failed", 0L)
            return false
        }
        return when (decision) {
            // The permit's job is the one to run: a listed job may carry empty fields.
            is NativeGroupMemberChangeAttemptDecision.Proceed -> perform(decision.job)
            // Core already recorded the refusal and its result; nothing more is written here.
            is NativeGroupMemberChangeAttemptDecision.Refused -> {
                recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "refused", 0L)
                true
            }
            NativeGroupMemberChangeAttemptDecision.NotPending -> false
        }
    }

    /** Returns true only when core recorded this attempt's outcome, which is when a result exists to upload. */
    private fun perform(job: NativeGroupMemberChangeJob): Boolean {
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
            // A not-done attempt fenced its conversation while in flight and clears at once, so held sends need a wake.
            if (recorded && decided.outcome == NativeGroupMemberChangeOutcome.NOT_DONE) runCatching { wakeSends() }
            if (commitEntered) runFenceReleasingScan(core, scan, wakeSends, onMarkerRead = { uploadLatch.trip(requestUpload) })
        }
        return recorded
    }

    /** Decides the attempt. [onCommitEntry] runs when the Go commit is dispatched on the captured lease. */
    private fun decide(job: NativeGroupMemberChangeJob, onCommitEntry: () -> Unit): Finish {
        val generation = go.ownerGeneration()
        if (generation <= 0 || !go.isCurrent()) return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "owner_not_current")
        val request = JSONObject()
            .put("request_id", job.requestId)
            .put("google_conversation_id", job.googleConversationId)
            .put("action", job.action.wireName())
            .put("member", job.member)
            .put("member_digest", job.memberDigest)
            .put("owner_generation", generation)
            .toString()

        val prepared = try {
            go.prepare(request)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "prepare_failed")
        }
        when (prepared) {
            "prepared" -> Unit
            "busy" -> return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.BUSY, "prepare_busy")
            "members_changed" -> return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.MEMBERS_CHANGED, "prepare_members_changed")
            "already_member" -> return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.ALREADY_MEMBER, "prepare_already_member")
            "not_member" -> return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.NOT_MEMBER, "prepare_not_member")
            else -> return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.REJECTED, "prepare_refused")
        }
        if (!go.isCurrent()) return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "owner_changed")

        // The commit is the single dispatch point. Only an entered commit can end unknown; a lost lease never enters.
        var entered = false
        val committed = try {
            go.commit(request) {
                entered = true
                onCommitEntry()
            }
        } catch (failure: Exception) {
            keepInterrupt(failure)
            return if (entered) Finish(NativeGroupMemberChangeOutcome.UNKNOWN, null, "commit_failed")
            else Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "commit_not_entered")
        }
        if (!entered) return Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "commit_not_entered")
        return when (committed) {
            "done" -> Finish(NativeGroupMemberChangeOutcome.DONE, null, "done")
            "not_done" -> Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.REJECTED, "commit_not_done")
            "rejected" -> Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.REJECTED, "commit_rejected")
            "expired" -> Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.EXPIRED, "commit_expired")
            else -> Finish(NativeGroupMemberChangeOutcome.UNKNOWN, null, "outcome_unknown")
        }
    }

    private fun unfinished(commitEntered: Boolean): Finish =
        if (commitEntered) Finish(NativeGroupMemberChangeOutcome.UNKNOWN, null, "commit_failed")
        else Finish(NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, "attempt_failed")

    /** Returns true when core recorded the outcome. */
    private fun settle(requestId: String, finish: Finish): Boolean {
        try {
            core.recordOutcome(requestId, finish.outcome, finish.reason)
        } catch (failure: Exception) {
            keepInterrupt(failure)
            recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, "record_failed", 0L)
            return false
        }
        recordGoogleMessagesLinkEvent(GROUP_MEMBER_KIND, finish.code, 0L)
        return true
    }

    private fun NativeGroupMemberChangeAction.wireName(): String = when (this) {
        NativeGroupMemberChangeAction.ADD -> "add"
        NativeGroupMemberChangeAction.REMOVE -> "remove"
    }

    private data class Finish(
        val outcome: NativeGroupMemberChangeOutcome,
        val reason: NativeGroupMemberChangeRefusal?,
        val code: String,
    )
}

/**
 * The core for one drain pass. The opener is called once; discovery, begin, record and the post-attempt fence calls all
 * go to that same client, so an outcome is written to the gateway that issued the permit even if the enrolment is
 * replaced mid-pass. Null when no client is open: the pass does not start.
 */
internal fun pinnedGroupMemberChangeCore(open: () -> NativeClientInterface?): RcsGroupMemberChangeCoreAdapter? {
    val client = open() ?: return null
    return RcsGroupMemberChangeCoreAdapter { client }
}

/** Production core port over the generated gateway client. Missing client means no attempt or fence work can be made. */
internal class RcsGroupMemberChangeCoreAdapter(private val client: () -> NativeClientInterface?) : RcsGroupMemberChangeCore {
    // Fails like the other calls when the client is absent: an empty ledger here would read as a settled discovery.
    override fun pendingJobs(): List<NativeGroupMemberChangeJob> =
        client()?.pendingGroupMemberChangeJobs() ?: throw IllegalStateException("group_member_client_unavailable")

    override fun begin(requestId: String): NativeGroupMemberChangeAttemptDecision =
        client()?.beginGroupMemberChangeAttempt(requestId) ?: throw IllegalStateException("group_member_client_unavailable")

    override fun recordOutcome(requestId: String, outcome: NativeGroupMemberChangeOutcome, reason: NativeGroupMemberChangeRefusal?) {
        client()?.recordGroupMemberChangeOutcome(requestId, outcome, reason) ?: throw IllegalStateException("group_member_client_unavailable")
    }

    override fun beginRefresh(): ULong = client()?.beginGroupMemberChangeRefresh() ?: throw IllegalStateException("group_member_client_unavailable")

    override fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt =
        client()?.releaseGroupMemberChangeFences(refreshMarker, snapshotToken) ?: throw IllegalStateException("group_member_client_unavailable")
}

/**
 * Production Go port. Every call runs on the captured lease, or fails closed when that owner is no longer current.
 * The seams let tests replace the lease capture, ownership and generation; production uses [LinkRuntime].
 */
internal class RcsGroupMemberChangeGoAdapter(
    private val lease: LinkHandleLease,
    /** Runs [operation] on the captured handle, or returns null without running it when the lease no longer owns it. */
    private val captured: (LinkHandleLease, (LinkHandle) -> String) -> String? =
        { owned, operation -> LinkRuntime.withCapturedLinkOperation(owned, operation) },
    private val owns: (LinkHandleLease) -> Boolean = { LinkRuntime.ownsObservationLease(it) },
    private val generation: (LinkHandleLease) -> Long? = { owned -> LinkRuntime.withCapturedLinkOperation(owned) { it.ownerGeneration() } },
) : RcsGroupMemberChangeGo {
    override fun ownerGeneration(): Long = generation(lease) ?: 0L

    override fun isCurrent(): Boolean = owns(lease)

    override fun prepare(requestJson: String): String =
        replyCode(captured(lease) { it.prepareGroupMemberChange(requestJson) })

    override fun commit(requestJson: String, onEntry: () -> Unit): String =
        replyCode(captured(lease) { handle ->
            onEntry()
            handle.commitPreparedGroupMemberChange(requestJson)
        })

    /** A reply without a parseable `code` field is treated as no reply: prepare refuses, commit is unknown. */
    private fun replyCode(reply: String?): String = reply
        ?.let { runCatching { JSONObject(it).optString("code") }.getOrNull() }
        .orEmpty()
}

private const val GROUP_MEMBER_KIND = "group_member"

private fun keepInterrupt(failure: Throwable) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
}
