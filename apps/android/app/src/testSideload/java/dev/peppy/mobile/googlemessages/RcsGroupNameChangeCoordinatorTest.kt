package dev.peppy.mobile.googlemessages

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeOutcome
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeRefusal

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsGroupNameChangeCoordinatorTest {
    @Test fun `done commit records done once, then reconciles the cached snapshot once and requests one upload`() {
        val trace = mutableListOf<String>()
        val core = NameFakeCore(trace, permit())
        val go = NameFakeGo(trace)
        RcsGroupNameChangeCoordinator(
            go, core,
            reconcileSnapshot = { trace += "reconcile" },
            requestUpload = { trace += "upload" },
            uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.DONE to null), core.outcomes)
        assertEquals(1, go.commits.size)
        assertEquals(
            listOf("settle", "pending", "begin", "prepare", "commit", "record:DONE", "reconcile", "upload"),
            trace,
        )
    }

    @Test fun `the request carries the job fields and the owner generation, and the commit replays the same request`() {
        val go = NameFakeGo(mutableListOf())
        RcsGroupNameChangeCoordinator(go, NameFakeCore(mutableListOf(), permit()), reconcileSnapshot = {}, uploadLatch = tripped()).drain()

        val request = JSONObject(go.prepared.single())
        assertEquals("request-1", request.getString("request_id"))
        assertEquals("g-conversation", request.getString("google_conversation_id"))
        assertEquals("Weekend plans", request.getString("name"))
        assertEquals(7L, request.getLong("owner_generation"))
        assertEquals(go.prepared.single(), go.commits.single())
    }

    @Test fun `the attempt uses the job carried by the permit, not the listed job`() {
        val listed = NativeGroupNameChangeJob("request-1", "conversation-1", "", "")
        val admitted = NativeGroupNameChangeJob("request-1", "conversation-1", "g-admitted", "Admitted name")
        val core = NameFakeCore(mutableListOf(), NativeGroupNameChangeAttemptDecision.Proceed(admitted), jobs = listOf(listed))
        val go = NameFakeGo(mutableListOf())
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = {}, uploadLatch = tripped()).drain()

        val request = JSONObject(go.prepared.single())
        assertEquals("g-admitted", request.getString("google_conversation_id"))
        assertEquals("Admitted name", request.getString("name"))
    }

    @Test fun `the outcome is recorded for the permit's request id`() {
        val admitted = NativeGroupNameChangeJob("request-2", "conversation-1", "g-admitted", "Name")
        val core = NameFakeCore(mutableListOf(), NativeGroupNameChangeAttemptDecision.Proceed(admitted), jobs = listOf(job("request-1")))
        RcsGroupNameChangeCoordinator(NameFakeGo(mutableListOf(), prepareReply = "busy"), core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf("request-2"), core.recorded)
    }

    @Test fun `prepare busy is not done, never commits, and never reconciles`() {
        val trace = mutableListOf<String>()
        val core = NameFakeCore(trace, permit())
        val go = NameFakeGo(trace, prepareReply = "busy")
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { trace += "reconcile" }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.BUSY), core.outcomes)
        assertEquals(0, go.commits.size)
        assertEquals(listOf("settle", "pending", "begin", "prepare", "record:NOT_DONE"), trace)
    }

    @Test fun `every other prepare reply is refused and never commits`() {
        for (code in listOf("rejected", "invalid_request", "", "unreadable")) {
            val trace = mutableListOf<String>()
            val core = NameFakeCore(trace, permit())
            val go = NameFakeGo(trace, prepareReply = code)
            RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile after a refusal") }, uploadLatch = tripped()).drain()

            assertEquals("prepare <$code>", listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.REJECTED), core.outcomes)
            assertEquals(0, go.commits.size)
        }
    }

    @Test fun `commit rejected and expired are not done with their refusals and never reconcile`() {
        val cases = listOf(
            "rejected" to NativeGroupNameChangeRefusal.REJECTED,
            "expired" to NativeGroupNameChangeRefusal.EXPIRED,
        )
        for ((code, refusal) in cases) {
            val core = NameFakeCore(mutableListOf(), permit())
            val go = NameFakeGo(mutableListOf(), commitReply = code)
            RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile when not done") }, uploadLatch = tripped()).drain()

            assertEquals("commit <$code>", listOf(NativeGroupNameChangeOutcome.NOT_DONE to refusal), core.outcomes)
            assertEquals(1, go.commits.size)
        }
    }

    @Test fun `outcome unknown and empty commit replies are unknown and never reconcile`() {
        for (code in listOf("outcome_unknown", "", "surprise")) {
            val trace = mutableListOf<String>()
            val core = NameFakeCore(trace, permit())
            val go = NameFakeGo(trace, commitReply = code)
            RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { trace += "reconcile" }, uploadLatch = tripped()).drain()

            assertEquals("commit <$code>", listOf(NativeGroupNameChangeOutcome.UNKNOWN to null), core.outcomes)
            assertTrue(trace.none { it == "reconcile" })
        }
    }

    @Test fun `commit exception after the commit was entered records unknown once and never retries`() {
        val trace = mutableListOf<String>()
        val core = NameFakeCore(trace, permit())
        val go = NameFakeGo(trace, commitFailure = IllegalStateException("synthetic"))
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { trace += "reconcile" }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.UNKNOWN to null), core.outcomes)
        assertEquals(1, go.commitAttempts)
        assertTrue(trace.none { it == "reconcile" })
    }

    @Test fun `commit exception before the commit was entered records link unavailable, never unknown`() {
        val core = NameFakeCore(mutableListOf(), permit())
        val go = NameFakeGo(mutableListOf(), commitFailureBeforeEntry = IllegalStateException("before entry"))
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
    }

    @Test fun `a lease lost before the commit is entered records link unavailable and is never unknown`() {
        val core = NameFakeCore(mutableListOf(), permit())
        val go = NameFakeGo(mutableListOf(), entryLost = true)
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
    }

    @Test fun `owner not current before prepare records link unavailable and never prepares`() {
        val core = NameFakeCore(mutableListOf(), permit())
        val go = NameFakeGo(mutableListOf(), current = false)
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.prepared.size)
    }

    @Test fun `owner change between prepare and commit records link unavailable without commit`() {
        val trace = mutableListOf<String>()
        val core = NameFakeCore(trace, permit())
        val go = NameFakeGo(trace, currentAfterPrepare = false)
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.commits.size)
    }

    @Test fun `a zero owner generation is treated as no owner`() {
        val core = NameFakeCore(mutableListOf(), permit())
        val go = NameFakeGo(mutableListOf(), generation = 0L)
        RcsGroupNameChangeCoordinator(go, core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.prepared.size)
    }

    @Test fun `a refused begin requests one upload and touches no Go call`() {
        var uploads = 0
        val trace = mutableListOf<String>()
        RcsGroupNameChangeCoordinator(
            NameFakeGo(trace),
            NameFakeCore(trace, NativeGroupNameChangeAttemptDecision.Refused(NativeGroupNameChangeRefusal.EXPIRED)),
            reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 },
            uploadLatch = tripped(),
        ).drain()

        assertEquals(1, uploads)
        assertEquals(listOf("settle", "pending", "begin"), trace)
    }

    @Test fun `a not pending begin touches no Go call and requests no upload from a result`() {
        val trace = mutableListOf<String>()
        var uploads = 0
        RcsGroupNameChangeCoordinator(
            NameFakeGo(trace),
            NameFakeCore(trace, NativeGroupNameChangeAttemptDecision.NotPending),
            reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 },
            uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf("settle", "pending", "begin"), trace)
        assertEquals(0, uploads)
    }

    @Test fun `settlement runs first even when no job is listed, and the first drain requests one recovery upload`() {
        val trace = mutableListOf<String>()
        var uploads = 0
        val coordinator = RcsGroupNameChangeCoordinator(
            NameFakeGo(trace), NameFakeCore(trace, permit(), jobs = emptyList()),
            reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 },
            uploadLatch = GroupNameUploadLatch(),
        )

        assertTrue(coordinator.drain())
        assertEquals(listOf("settle", "pending"), trace)
        assertEquals(1, uploads)
        assertTrue(coordinator.drain())
        assertEquals(1, uploads)
    }

    @Test fun `a failed settlement starts no attempt, requests nothing, and is retried by the next drain`() {
        val trace = mutableListOf<String>()
        var uploads = 0
        var failNext = true
        val core = object : RcsGroupNameChangeCore by NameFakeCore(trace, permit()) {
            override fun settleInterrupted() {
                trace += "settle"
                if (failNext) {
                    failNext = false
                    throw IllegalStateException("settle")
                }
            }
        }
        val coordinator = RcsGroupNameChangeCoordinator(
            NameFakeGo(trace), core, reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 }, uploadLatch = GroupNameUploadLatch(),
        )

        assertFalse(coordinator.drain())
        assertEquals(listOf("settle"), trace)
        assertEquals(0, uploads)
        assertTrue(coordinator.drain())
        assertEquals(1, uploads)
    }

    @Test fun `a failed discovery settles nothing and leaves the recovery latch untripped`() {
        var uploads = 0
        val inner = NameFakeCore(mutableListOf(), permit(), jobs = emptyList())
        var failNext = true
        val flaky = object : RcsGroupNameChangeCore by inner {
            override fun pendingJobs(): List<NativeGroupNameChangeJob> {
                if (failNext) {
                    failNext = false
                    throw IllegalStateException("pending")
                }
                return inner.pendingJobs()
            }
        }
        val latch = GroupNameUploadLatch()
        val coordinator = RcsGroupNameChangeCoordinator(
            NameFakeGo(mutableListOf()), flaky, reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 }, uploadLatch = latch,
        )

        assertFalse(coordinator.drain())
        assertEquals(0, uploads)
        assertFalse(latch.isTripped)
        assertTrue(coordinator.drain())
        assertEquals(1, uploads)
    }

    @Test fun `a stopped drain begins no further job, but the in-flight attempt still records`() {
        val core = NameFakeCore(mutableListOf(), permit(), jobs = listOf(job("request-1"), job("request-2")))
        val coordinator = RcsGroupNameChangeCoordinator(
            NameFakeGo(mutableListOf()), core, reconcileSnapshot = { error("no reconcile") },
            uploadLatch = tripped(),
            // Running until the first attempt records its outcome, then stopped.
            shouldContinue = { core.outcomes.isEmpty() },
        )
        coordinator.drain()

        assertEquals(listOf("request-1"), core.begun)
        assertEquals(1, core.outcomes.size)
    }

    @Test fun `an interrupted drain begins no further attempt and keeps the interrupt`() {
        val core = NameFakeCore(mutableListOf(), permit(), jobs = listOf(job("request-1")))
        Thread.currentThread().interrupt()
        try {
            RcsGroupNameChangeCoordinator(NameFakeGo(mutableListOf()), core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = tripped()).drain()
            assertEquals(emptyList<String>(), core.begun)
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `a failing reconcile after done changes no recorded outcome`() {
        val core = NameFakeCore(mutableListOf(), permit())
        RcsGroupNameChangeCoordinator(
            NameFakeGo(mutableListOf()), core,
            reconcileSnapshot = { throw IllegalStateException("snapshot") },
            uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.DONE to null), core.outcomes)
    }

    @Test fun `startup settlement settles without any Go lease and trips the one upload, and a second call requests none`() {
        val trace = mutableListOf<String>()
        var uploads = 0
        val latch = GroupNameUploadLatch()
        val core = NameFakeCore(trace, permit())

        assertTrue(settleInterruptedGroupNameChangesOnStartup(core, latch) { uploads += 1 })
        assertEquals(listOf("settle"), trace)
        assertEquals(1, uploads)
        assertTrue(latch.isTripped)

        assertTrue(settleInterruptedGroupNameChangesOnStartup(core, latch) { uploads += 1 })
        assertEquals(1, uploads)
    }

    @Test fun `startup settlement that fails records nothing to upload and reports false`() {
        var uploads = 0
        val latch = GroupNameUploadLatch()
        val core = object : RcsGroupNameChangeCore by NameFakeCore(mutableListOf(), permit()) {
            override fun settleInterrupted() {
                throw IllegalStateException("settle")
            }
        }

        assertFalse(settleInterruptedGroupNameChangesOnStartup(core, latch) { uploads += 1 })
        assertEquals(0, uploads)
        assertFalse(latch.isTripped)
    }

    @Test fun `a drain after a startup settlement does not claim a second upload`() {
        var uploads = 0
        val latch = GroupNameUploadLatch()
        val core = NameFakeCore(mutableListOf(), permit(), jobs = emptyList())
        settleInterruptedGroupNameChangesOnStartup(core, latch) { uploads += 1 }

        RcsGroupNameChangeCoordinator(
            NameFakeGo(mutableListOf()), core, reconcileSnapshot = { error("no reconcile") },
            requestUpload = { uploads += 1 }, uploadLatch = latch,
        ).drain()
        assertEquals(1, uploads)
    }

    private fun tripped() = GroupNameUploadLatch().apply { trip {} }

    private fun permit() = NativeGroupNameChangeAttemptDecision.Proceed(job("request-1"))

    private fun job(requestId: String) = NativeGroupNameChangeJob(requestId, "conversation-1", "g-conversation", "Weekend plans")
}

private class NameFakeCore(
    private val trace: MutableList<String>,
    private val decision: NativeGroupNameChangeAttemptDecision,
    private val jobs: List<NativeGroupNameChangeJob> = listOf(NativeGroupNameChangeJob("request-1", "conversation-1", "g-conversation", "Weekend plans")),
) : RcsGroupNameChangeCore {
    val begun = mutableListOf<String>()
    val recorded = mutableListOf<String>()
    val outcomes = mutableListOf<Pair<NativeGroupNameChangeOutcome, NativeGroupNameChangeRefusal?>>()

    override fun settleInterrupted() {
        trace += "settle"
    }

    override fun pendingJobs(): List<NativeGroupNameChangeJob> {
        trace += "pending"
        return jobs
    }

    override fun begin(requestId: String): NativeGroupNameChangeAttemptDecision {
        trace += "begin"
        begun += requestId
        return decision
    }

    override fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?) {
        trace += "record:$outcome"
        recorded += requestId
        outcomes += outcome to reason
    }
}

private class NameFakeGo(
    private val trace: MutableList<String>,
    private val generation: Long = 7L,
    private val current: Boolean = true,
    private val currentAfterPrepare: Boolean = true,
    private val prepareReply: String = "prepared",
    private val commitReply: String = "done",
    private val commitFailure: Throwable? = null,
    private val commitFailureBeforeEntry: Throwable? = null,
    /** The captured lease was retired before dispatch: the commit never enters and replies with no code. */
    private val entryLost: Boolean = false,
) : RcsGroupNameChangeGo {
    val prepared = mutableListOf<String>()
    val commits = mutableListOf<String>()
    var commitAttempts = 0
    private var prepareDone = false

    override fun ownerGeneration(): Long = generation

    override fun isCurrent(): Boolean = if (prepareDone) currentAfterPrepare else current

    override fun prepare(requestJson: String): String {
        trace += "prepare"
        prepared += requestJson
        prepareDone = true
        return prepareReply
    }

    override fun commit(requestJson: String, onEntry: () -> Unit): String {
        trace += "commit"
        commitAttempts += 1
        commitFailureBeforeEntry?.let { throw it }
        if (entryLost) return ""
        onEntry()
        commitFailure?.let { throw it }
        commits += requestJson
        return commitReply
    }
}
