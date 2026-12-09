package dev.peppy.mobile.googlemessages

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAction
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeOutcome
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeRefusal

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsGroupMemberChangeCoordinatorTest {
    @Test fun `done commit records done once, then the refresh marker, scan and release run in that order`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), releaseCount = 2u)
        val go = FakeMemberGo(trace)
        RcsGroupMemberChangeCoordinator(go, core, scan = { trace += "scan"; ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.DONE to null), core.outcomes)
        assertEquals(1, go.commits.size)
        assertEquals(
            listOf("begin", "prepare", "commit", "record:DONE", "marker", "scan", "release:7:$TOKEN", "wake"),
            trace,
        )
    }

    @Test fun `the request carries the job fields and the owner generation`() {
        val go = FakeMemberGo(mutableListOf())
        RcsGroupMemberChangeCoordinator(go, FakeMemberCore(mutableListOf(), permit(NativeGroupMemberChangeAction.REMOVE)), scan = { ready(TOKEN) }, wakeSends = {}).drain()

        val request = JSONObject(go.prepared.single())
        assertEquals("request-1", request.getString("request_id"))
        assertEquals("g-conversation", request.getString("google_conversation_id"))
        assertEquals("remove", request.getString("action"))
        assertEquals("+15551230001", request.getString("member"))
        assertEquals("digest-1", request.getString("member_digest"))
        assertEquals(7L, request.getLong("owner_generation"))
        assertEquals(go.prepared.single(), go.commits.single())
    }

    @Test fun `the attempt uses the job carried by the permit, not the listed job`() {
        // Listed jobs may be unrunnable and carry empty fields; the permit's job is the one that was admitted.
        val listed = NativeGroupMemberChangeJob("request-1", "conversation-1", "", NativeGroupMemberChangeAction.ADD, "+15551230001", "")
        val admitted = NativeGroupMemberChangeJob("request-1", "conversation-1", "g-admitted", NativeGroupMemberChangeAction.REMOVE, "+15551230009", "digest-admitted")
        val core = FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.Proceed(admitted), jobs = listOf(listed))
        val go = FakeMemberGo(mutableListOf())
        RcsGroupMemberChangeCoordinator(go, core, scan = { ready(TOKEN) }, wakeSends = {}).drain()

        val request = JSONObject(go.prepared.single())
        assertEquals("g-admitted", request.getString("google_conversation_id"))
        assertEquals("remove", request.getString("action"))
        assertEquals("+15551230009", request.getString("member"))
        assertEquals("digest-admitted", request.getString("member_digest"))
        assertEquals(listOf(NativeGroupMemberChangeOutcome.DONE to null), core.outcomes)
    }

    @Test fun `the outcome is recorded for the permit's request id`() {
        val admitted = NativeGroupMemberChangeJob("request-2", "conversation-1", "g-admitted", NativeGroupMemberChangeAction.ADD, "+15551230001", "digest-1")
        val core = FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.Proceed(admitted), jobs = listOf(job("request-1")))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf(), prepareReply = "busy"), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf("request-2"), core.recorded)
    }

    @Test fun `every prepare reply maps to its refusal and never commits`() {
        val cases = mapOf(
            "busy" to NativeGroupMemberChangeRefusal.BUSY,
            "members_changed" to NativeGroupMemberChangeRefusal.MEMBERS_CHANGED,
            "already_member" to NativeGroupMemberChangeRefusal.ALREADY_MEMBER,
            "not_member" to NativeGroupMemberChangeRefusal.NOT_MEMBER,
            "invalid_request" to NativeGroupMemberChangeRefusal.REJECTED,
            "rejected" to NativeGroupMemberChangeRefusal.REJECTED,
            "" to NativeGroupMemberChangeRefusal.REJECTED,
            "unreadable" to NativeGroupMemberChangeRefusal.REJECTED,
        )
        for ((code, refusal) in cases) {
            val trace = mutableListOf<String>()
            val core = FakeMemberCore(trace, permit())
            val go = FakeMemberGo(trace, prepareReply = code)
            RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan after a refusal") }, wakeSends = {}).drain()

            assertEquals(code, listOf(NativeGroupMemberChangeOutcome.NOT_DONE to refusal), core.outcomes)
            assertEquals(0, go.commits.size)
            assertEquals(listOf("begin", "prepare", "record:NOT_DONE"), trace)
        }
    }

    @Test fun `prepare exception records not done as link unavailable and never commits`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit())
        val go = FakeMemberGo(trace, prepareFailure = IllegalStateException("synthetic"))
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.commits.size)
    }

    @Test fun `owner not current before prepare records link unavailable and never prepares`() {
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), current = false)
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.prepared.size)
    }

    @Test fun `a zero owner generation is treated as no owner`() {
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), generation = 0L)
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.prepared.size)
    }

    @Test fun `owner change between prepare and commit records link unavailable without commit`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit())
        val go = FakeMemberGo(trace, currentAfterPrepare = false)
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.commits.size)
        assertEquals(listOf("begin", "prepare", "record:NOT_DONE"), trace)
    }

    @Test fun `commit replies map to done, not done, rejected, expired and unknown`() {
        val cases = listOf(
            Triple("done", NativeGroupMemberChangeOutcome.DONE, null),
            Triple("not_done", NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.REJECTED),
            Triple("rejected", NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.REJECTED),
            Triple("expired", NativeGroupMemberChangeOutcome.NOT_DONE, NativeGroupMemberChangeRefusal.EXPIRED),
            Triple("outcome_unknown", NativeGroupMemberChangeOutcome.UNKNOWN, null),
            Triple("", NativeGroupMemberChangeOutcome.UNKNOWN, null),
            Triple("surprise", NativeGroupMemberChangeOutcome.UNKNOWN, null),
        )
        for ((code, outcome, reason) in cases) {
            val core = FakeMemberCore(mutableListOf(), permit())
            val go = FakeMemberGo(mutableListOf(), commitReply = code)
            RcsGroupMemberChangeCoordinator(go, core, scan = { ready(TOKEN) }, wakeSends = {}).drain()

            assertEquals(code, listOf(outcome to reason), core.outcomes)
            assertEquals(1, go.commits.size)
        }
    }

    @Test fun `commit exception after dispatch began records unknown once and never retries`() {
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), commitFailure = IllegalStateException("synthetic"))
        RcsGroupMemberChangeCoordinator(go, core, scan = { ready(TOKEN) }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.UNKNOWN to null), core.outcomes)
        assertEquals(1, go.commitAttempts)
    }

    @Test fun `a lease lost before the commit is entered records link unavailable and is never unknown`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), releaseCount = 1u)
        val go = FakeMemberGo(trace, entryLost = true)
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(listOf("begin", "prepare", "commit", "record:NOT_DONE"), trace)
    }

    @Test fun `a commit that throws before it is entered records link unavailable, not unknown`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit())
        val go = FakeMemberGo(trace, commitFailureBeforeEntry = IllegalStateException("before entry"))
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertTrue(trace.none { it == "marker" || it == "scan" })
    }

    @Test fun `an exception from the owner check records one outcome and no commit`() {
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), generationFailure = IllegalStateException("synthetic"))
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.prepared.size)
    }

    @Test fun `an exception from the owner check after prepare records link unavailable without commit`() {
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), currentFailureAfterPrepare = IllegalStateException("synthetic"))
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes)
        assertEquals(0, go.commits.size)
    }

    @Test fun `a failing outcome record after commit still runs the fenced refresh`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), recordFailure = IllegalStateException("record"), releaseCount = 1u)
        val go = FakeMemberGo(trace)
        RcsGroupMemberChangeCoordinator(go, core, scan = { trace += "scan"; ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(1, go.commits.size)
        assertEquals(listOf("marker", "scan", "release:7:$TOKEN", "wake"), trace.dropWhile { it != "marker" })
    }

    @Test fun `a refused or not pending attempt touches nothing and runs no refresh`() {
        val trace = mutableListOf<String>()
        val refused = FakeMemberCore(trace, NativeGroupMemberChangeAttemptDecision.Refused(NativeGroupMemberChangeRefusal.EXPIRED))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), refused, scan = { error("no scan") }, wakeSends = {}).drain()

        val notPending = FakeMemberCore(trace, NativeGroupMemberChangeAttemptDecision.NotPending)
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), notPending, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(emptyList<Pair<NativeGroupMemberChangeOutcome, NativeGroupMemberChangeRefusal?>>(), refused.outcomes)
        assertEquals(emptyList<String>(), trace.filter { it != "begin" })
    }

    @Test fun `a failing begin records nothing and touches no Go call or refresh`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), beginFailure = IllegalStateException("begin"))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(emptyList<Pair<NativeGroupMemberChangeOutcome, NativeGroupMemberChangeRefusal?>>(), core.outcomes)
        assertEquals(listOf("begin"), trace)
    }

    @Test fun `a failing pending-job read starts no attempt`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), pendingFailure = IllegalStateException("pending"))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(emptyList<String>(), trace)
    }

    @Test fun `jobs are attempted in order and each gets exactly one outcome`() {
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = listOf(job("request-1"), job("request-2")))
        val go = FakeMemberGo(mutableListOf(), commitReply = "done")
        RcsGroupMemberChangeCoordinator(go, core, scan = { ready(TOKEN) }, wakeSends = {}).drain()

        assertEquals(listOf("request-1", "request-2"), core.begun)
        assertEquals(2, core.outcomes.size)
        assertEquals(2, go.commits.size)
    }

    @Test fun `a drain started during a Go call is a no-op and the running drain finishes the work`() {
        lateinit var coordinator: RcsGroupMemberChangeCoordinator
        val core = FakeMemberCore(mutableListOf(), permit())
        val go = FakeMemberGo(mutableListOf(), onPrepare = { coordinator.drain() })
        coordinator = RcsGroupMemberChangeCoordinator(go, core, scan = { ready(TOKEN) }, wakeSends = {})
        coordinator.drain()

        assertEquals(1, core.pendingCalls)
        assertEquals(1, core.outcomes.size)
    }

    @Test fun `an attempt with no commit records no refresh and no release`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), releaseCount = 3u)
        val go = FakeMemberGo(trace, prepareReply = "busy")
        RcsGroupMemberChangeCoordinator(go, core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertTrue(trace.none { it.startsWith("marker") || it.startsWith("release") })
    }

    @Test fun `unknown outcome still refreshes and releases only after its record`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), releaseCount = 1u)
        val go = FakeMemberGo(trace, commitReply = "outcome_unknown")
        RcsGroupMemberChangeCoordinator(go, core, scan = { trace += "scan"; ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.UNKNOWN to null), core.outcomes)
        assertEquals(listOf("record:UNKNOWN", "marker", "scan", "release:7:$TOKEN", "wake"), trace.dropWhile { it != "record:UNKNOWN" })
    }

    @Test fun `a scan that is not ready or did not ingest a snapshot releases nothing`() {
        val cases = listOf(
            RcsGroupScan(indexReady = false, ingested = false, snapshotToken = null),
            RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null),
        )
        for (scan in cases) {
            val trace = mutableListOf<String>()
            val core = FakeMemberCore(trace, permit(), releaseCount = 1u)
            RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { scan }, wakeSends = { trace += "wake" }).drain()

            assertTrue(trace.none { it.startsWith("release") || it == "wake" })
        }
    }

    @Test fun `a failing marker still scans and releases nothing`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), markerFailure = IllegalStateException("marker"), releaseCount = 1u)
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { trace += "scan"; ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(listOf("scan"), trace.filter { it == "scan" || it == "wake" || it.startsWith("release") })
    }

    @Test fun `a failing release is swallowed and does not wake sends`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), releaseFailure = IllegalStateException("release"))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(1, core.outcomes.size)
        assertTrue(trace.none { it == "wake" })
    }

    @Test fun `sends are woken only when a release changed something`() {
        val woken = mutableListOf<String>()
        val none = FakeMemberCore(mutableListOf(), permit(), releaseCount = 0u)
        RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf()), none, scan = { ready(TOKEN) }, wakeSends = { woken += "none" }).drain()
        assertEquals(emptyList<String>(), woken)

        val some = FakeMemberCore(mutableListOf(), permit(), releaseCount = 2u)
        RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf()), some, scan = { ready(TOKEN) }, wakeSends = { woken += "some" }).drain()
        assertEquals(listOf("some"), woken)
    }

    @Test fun `a zero marker from the core means nothing is releasable, so no release call and no wake`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), markerValue = 0uL, releaseCount = 4u)
        RcsGroupMemberChangeCoordinator(FakeMemberGo(trace), core, scan = { trace += "scan"; ready(TOKEN) }, wakeSends = { trace += "wake" }).drain()

        assertEquals(listOf("begin", "prepare", "commit", "record:DONE", "marker", "scan"), trace)
    }

    @Test fun `a refusal with no Google activity requests exactly one gateway upload`() {
        var uploads = 0
        val core = FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.Refused(NativeGroupMemberChangeRefusal.EXPIRED))
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), core, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = tripped(),
        ).drain()

        assertEquals(1, uploads)
    }

    @Test fun `a recorded outcome requests one gateway upload`() {
        var uploads = 0
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), permit()), scan = { ready(TOKEN) }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = tripped(),
        ).drain()

        assertEquals(1, uploads)
    }

    @Test fun `the first drain requests one upload even when it found nothing, and later empty drains request none`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = emptyList())
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), core, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = latch,
        )

        coordinator.drain()
        assertEquals(1, uploads)
        coordinator.drain()
        coordinator.drain()
        assertEquals(1, uploads)
        assertTrue(latch.isTripped)
    }

    @Test fun `a drain that stopped before its first job leaves the first-drain latch for a later drain`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        var running = false
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = emptyList())
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), core, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = latch, shouldContinue = { running },
        )
        coordinator.drain()
        assertFalse(latch.isTripped)
        running = true
        coordinator.drain()
        assertEquals(1, uploads)
    }

    @Test fun `a stopped service begins no further attempt`() {
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = listOf(job("request-1"), job("request-2")))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf()), core, scan = { ready(TOKEN) }, wakeSends = {}, shouldContinue = { false }).drain()

        assertEquals(emptyList<String>(), core.begun)
    }

    @Test fun `an interrupted drain begins no further attempt and keeps the interrupt`() {
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = listOf(job("request-1")))
        Thread.currentThread().interrupt()
        try {
            RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf()), core, scan = { ready(TOKEN) }, wakeSends = {}).drain()
            assertEquals(emptyList<String>(), core.begun)
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `a begin that throws is recorded by nothing and is documented as fail closed`() {
        val core = FakeMemberCore(mutableListOf(), permit(), beginFailure = IllegalStateException("begin"))
        RcsGroupMemberChangeCoordinator(FakeMemberGo(mutableListOf()), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(emptyList<Pair<NativeGroupMemberChangeOutcome, NativeGroupMemberChangeRefusal?>>(), core.outcomes)
    }

    @Test fun `the index scan proof needs an explicit ok code and index scanned`() {
        assertTrue(indexScanProvesSnapshot("""{"code":"ok","index":"scanned"}"""))
        assertFalse(indexScanProvesSnapshot("""{"code":"ok"}"""))
        assertFalse(indexScanProvesSnapshot("""{"code":"ok","index":"unknown"}"""))
        assertFalse(indexScanProvesSnapshot("""{"code":"ok","index":"reused"}"""))
        assertFalse(indexScanProvesSnapshot("""{"code":"ok","index":"adopted"}"""))
        assertFalse(indexScanProvesSnapshot("""{"code":"pending_conversation_events","index":"scanned"}"""))
        assertFalse(indexScanProvesSnapshot("not json"))
        assertFalse(indexScanProvesSnapshot(""))
    }

    @Test fun `process start with an interrupted attempt and no pending jobs requests exactly one upload, and later empty drains none`() {
        var uploads = 0
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), permit(), jobs = emptyList()),
            scan = { error("no scan") }, wakeSends = {}, requestUpload = { uploads += 1 }, uploadLatch = GroupMemberUploadLatch(),
        )

        coordinator.drain()
        assertEquals(1, uploads)
        coordinator.drain()
        assertEquals(1, uploads)
    }

    @Test fun `a refresh marker read before any drain requests exactly one upload, and empty drains after it request none`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        val trace = mutableListOf<String>()
        val fences = FakeMemberCore(trace, permit(), jobs = emptyList(), markerValue = 0uL)
        readFenceMarker(fences, onMarkerRead = { latch.trip { uploads += 1 } })
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(trace), fences, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = latch,
        )

        coordinator.drain()
        coordinator.drain()
        assertEquals(1, uploads)
    }

    @Test fun `a begun attempt that ends not done wakes the send work once, for text and media alike`() {
        val wakes = mutableListOf<String>()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf(), prepareReply = "busy"), FakeMemberCore(mutableListOf(), permit()),
            scan = { error("no scan") }, wakeSends = { wakes += "send" }, uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf("send"), wakes)
    }

    @Test fun `a commit that was never entered and ends not done still wakes the send work once`() {
        val wakes = mutableListOf<String>()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf(), entryLost = true), FakeMemberCore(mutableListOf(), permit()),
            scan = { error("no scan") }, wakeSends = { wakes += "send" }, uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf("send"), wakes)
    }

    @Test fun `a done attempt wakes the send work only through a release that changed something`() {
        val wakes = mutableListOf<String>()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), permit(), releaseCount = 0u),
            scan = { ready(TOKEN) }, wakeSends = { wakes += "send" }, uploadLatch = tripped(),
        ).drain()

        assertEquals(emptyList<String>(), wakes)
    }

    @Test fun `a refused or not pending begin never wakes the send work`() {
        val wakes = mutableListOf<String>()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.Refused(NativeGroupMemberChangeRefusal.EXPIRED)),
            scan = { error("no scan") }, wakeSends = { wakes += "send" }, uploadLatch = tripped(),
        ).drain()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.NotPending),
            scan = { error("no scan") }, wakeSends = { wakes += "send" }, uploadLatch = tripped(),
        ).drain()

        assertEquals(emptyList<String>(), wakes)
    }

    @Test fun `a recorded outcome that failed to record requests no upload`() {
        var uploads = 0
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), permit(), recordFailure = IllegalStateException("record")),
            scan = { ready(TOKEN) }, wakeSends = {}, requestUpload = { uploads += 1 }, uploadLatch = tripped(),
        ).drain()

        assertEquals(0, uploads)
    }

    @Test fun `a completed drain that enqueued a result and also owes the recovery upload requests one upload`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), NativeGroupMemberChangeAttemptDecision.Refused(NativeGroupMemberChangeRefusal.EXPIRED)),
            scan = { error("no scan") }, wakeSends = {}, requestUpload = { uploads += 1 }, uploadLatch = latch,
        ).drain()

        assertEquals(1, uploads)
        assertTrue(latch.isTripped)
    }

    @Test fun `the discovery call precedes the single recovery upload, and a second empty wake requests nothing`() {
        val trace = mutableListOf<String>()
        val core = FakeMemberCore(trace, permit(), jobs = emptyList())
        val discovering = object : RcsGroupMemberChangeCore by core {
            override fun pendingJobs(): List<NativeGroupMemberChangeJob> = core.pendingJobs().also { trace += "pending" }
        }
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(trace), discovering, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { trace += "upload" }, uploadLatch = GroupMemberUploadLatch(),
        )

        assertTrue(coordinator.drain())
        assertEquals(listOf("pending", "upload"), trace)
        assertTrue(coordinator.drain())
        assertEquals("a second empty wake discovers again but requests nothing", 1, trace.count { it == "upload" })
    }

    @Test fun `a failed discovery is not settled and leaves the recovery latch untripped, so the next drain requests one upload`() {
        var uploads = 0
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = emptyList())
        var failNext = true
        val flaky = object : RcsGroupMemberChangeCore by core {
            override fun pendingJobs(): List<NativeGroupMemberChangeJob> {
                if (failNext) {
                    failNext = false
                    throw IllegalStateException("discovery")
                }
                return core.pendingJobs()
            }
        }
        val latch = GroupMemberUploadLatch()
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), flaky, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = latch,
        )

        assertFalse(coordinator.drain())
        assertEquals(0, uploads)
        assertTrue(coordinator.drain())
        assertEquals(1, uploads)
    }

    @Test fun `a drain stopped by the service is not settled and leaves the recovery latch for a later drain`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), FakeMemberCore(mutableListOf(), permit(), jobs = emptyList()),
            scan = { error("no scan") }, wakeSends = {}, requestUpload = { uploads += 1 }, uploadLatch = latch,
            shouldContinue = { false },
        )

        assertFalse(coordinator.drain())
        assertFalse(latch.isTripped)
        assertEquals(0, uploads)
    }

    @Test fun `a failed refresh-marker read leaves the recovery latch untripped, and the next successful read requests one upload`() {
        var uploads = 0
        val latch = GroupMemberUploadLatch()
        var failNext = true
        val fences = object : RcsGroupFenceCore {
            override fun beginRefresh(): ULong {
                if (failNext) {
                    failNext = false
                    throw IllegalStateException("marker")
                }
                return 0uL
            }

            override fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt = 0u
        }

        readFenceMarker(fences, onMarkerRead = { latch.trip { uploads += 1 } })
        assertEquals(0, uploads)
        readFenceMarker(fences, onMarkerRead = { latch.trip { uploads += 1 } })
        assertEquals(1, uploads)
    }

    @Test fun `while a fence survives, readiness forces one full scan, then reads a marker on every pass and never releases from reused ensures`() {
        val core = CountingFenceCore(marker = 7uL)
        val policy = FenceReadinessPolicy()
        var forced = 0
        var ensures = 0
        val wakes = mutableListOf<String>()
        repeat(5) {
            policy.scan(
                core, onMarkerRead = {},
                fullScan = { forced += 1; RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
                ensure = { ensures += 1; RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
                wakeSends = { wakes += "wake" },
            )
        }

        assertEquals(1, forced)
        assertEquals(5, core.markers)
        assertEquals(4, ensures)
        assertEquals(0, core.releases)
        assertEquals(emptyList<String>(), wakes)
    }

    @Test fun `after the forced scan failed to release, a later scanned ensure releases with its own marker and wakes once, and the next pass reads zero`() {
        val core = CountingFenceCore(marker = 7uL, releaseCount = 2u)
        val policy = FenceReadinessPolicy()
        val wakes = mutableListOf<String>()
        policy.scan(
            core, onMarkerRead = {},
            fullScan = { RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
            ensure = { error("the forced scan is the first pass") },
            wakeSends = { wakes += "wake" },
        )
        policy.scan(
            core, onMarkerRead = {},
            fullScan = { error("the budget is spent") },
            ensure = { RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
            wakeSends = { wakes += "wake" },
        )
        assertEquals(0, core.releases)

        policy.scan(
            core, onMarkerRead = {},
            fullScan = { error("the budget is spent") },
            ensure = { RcsGroupScan(indexReady = true, ingested = true, snapshotToken = TOKEN) },
            wakeSends = { wakes += "wake" },
        )
        // The forced scan took 7, the reused pass 8; the releasing pass releases with its own marker, 9.
        assertEquals(listOf(9uL to TOKEN), core.releasedWith)
        assertEquals(listOf("wake"), wakes)

        core.releasable = false
        policy.scan(
            core, onMarkerRead = {},
            fullScan = { error("the budget is spent") },
            ensure = { RcsGroupScan(indexReady = true, ingested = true, snapshotToken = TOKEN) },
            wakeSends = { wakes += "wake" },
        )
        assertEquals(1, core.releases)
        assertEquals(listOf("wake"), wakes)
    }

    @Test fun `with no releasable fence the pass takes ensure and leaves the forced scan for a later fence`() {
        val core = CountingFenceCore(marker = 7uL)
        core.releasable = false
        val policy = FenceReadinessPolicy()
        var forced = 0
        policy.scan(
            core, onMarkerRead = {},
            fullScan = { forced += 1; RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
            ensure = { RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
            wakeSends = {},
        )
        assertEquals(0, forced)

        core.releasable = true
        policy.scan(
            core, onMarkerRead = {},
            fullScan = { forced += 1; RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) },
            ensure = { error("the forced scan is available") },
            wakeSends = {},
        )
        assertEquals(1, forced)
    }

    @Test fun `a fresh process gets its own forced scan, and a scan that ingests releases the fence it proves`() {
        val core = CountingFenceCore(marker = 7uL, releaseCount = 2u)
        val wakes = mutableListOf<String>()
        FenceReadinessPolicy().scan(
            core, onMarkerRead = {},
            fullScan = { RcsGroupScan(indexReady = true, ingested = true, snapshotToken = TOKEN) },
            ensure = { error("no ensure while the forced scan is available") },
            wakeSends = { wakes += "wake" },
        )

        assertEquals(listOf(7uL to TOKEN), core.releasedWith)
        assertEquals(listOf("wake"), wakes)
    }

    @Test fun `an unavailable gateway client fails discovery and every other core call, never reporting an empty ledger`() {
        val adapter = RcsGroupMemberChangeCoreAdapter { null }
        val calls = listOf<() -> Any?>(
            { adapter.pendingJobs() },
            { adapter.begin("request-1") },
            { adapter.recordOutcome("request-1", NativeGroupMemberChangeOutcome.DONE, null) },
            { adapter.beginRefresh() },
            { adapter.releaseFences(1uL, TOKEN) },
        )
        for ((index, call) in calls.withIndex()) {
            try {
                call()
                org.junit.Assert.fail("core call $index reported success without a client")
            } catch (expected: IllegalStateException) {
                // Each call fails closed; none may read as an empty ledger or a settled outcome.
            }
        }
    }

    @Test fun `a drain with no client settles nothing, and the first drain with a client settles once and requests one recovery upload`() {
        var available = false
        var settlements = 0
        var uploads = 0
        val core = FakeMemberCore(mutableListOf(), permit(), jobs = emptyList())
        val gated = object : RcsGroupMemberChangeCore by core {
            override fun pendingJobs(): List<NativeGroupMemberChangeJob> {
                if (!available) throw IllegalStateException("group_member_client_unavailable")
                settlements += 1
                return core.pendingJobs()
            }
        }
        val coordinator = RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf()), gated, scan = { error("no scan") }, wakeSends = {},
            requestUpload = { uploads += 1 }, uploadLatch = GroupMemberUploadLatch(),
        )

        assertFalse(coordinator.drain())
        assertEquals(0, uploads)
        available = true
        assertTrue(coordinator.drain())
        assertEquals(1, settlements)
        assertEquals(1, uploads)
        assertTrue(coordinator.drain())
        assertEquals(1, uploads)
    }

    @Test fun `a pass with no gateway client does not start, and one pass settles every outcome on the client that issued its permit`() {
        assertNull(pinnedGroupMemberChangeCore { null })

        val issuing = FakeGatewayClient(pending = listOf(job()), begin = permit())
        val replacement = FakeGatewayClient(pending = listOf(job()), begin = NativeGroupMemberChangeAttemptDecision.NotPending)
        var opens = 0
        // The opener returns the issuing client once, then a replacement, as re-enrolment would.
        val core = pinnedGroupMemberChangeCore { if (++opens == 1) issuing.client else replacement.client }!!
        RcsGroupMemberChangeCoordinator(
            FakeMemberGo(mutableListOf(), prepareReply = "busy"), core, scan = { error("no scan") }, wakeSends = {},
            requestUpload = {}, uploadLatch = tripped(),
        ).drain()

        assertEquals(listOf("pending", "begin", "record"), issuing.calls)
        assertEquals(emptyList<String>(), replacement.calls)
    }

    private fun ready(token: String) = RcsGroupScan(indexReady = true, ingested = true, snapshotToken = token)

    /** A latch another path already tripped, so only the per-drain request counts in the test. */
    private fun tripped() = GroupMemberUploadLatch().apply { trip {} }

    private fun permit(action: NativeGroupMemberChangeAction = NativeGroupMemberChangeAction.ADD) =
        NativeGroupMemberChangeAttemptDecision.Proceed(job("request-1", action))

    private fun job(requestId: String, action: NativeGroupMemberChangeAction = NativeGroupMemberChangeAction.ADD) = NativeGroupMemberChangeJob(
        requestId = requestId,
        conversationId = "conversation-1",
        googleConversationId = "g-conversation",
        action = action,
        member = "+15551230001",
        memberDigest = "digest-1",
    )

    private companion object {
        const val TOKEN = "token-1"
    }
}

private class FakeMemberCore(
    private val trace: MutableList<String>,
    private val decision: NativeGroupMemberChangeAttemptDecision,
    private val jobs: List<NativeGroupMemberChangeJob> = listOf(
        NativeGroupMemberChangeJob("request-1", "conversation-1", "g-conversation", NativeGroupMemberChangeAction.ADD, "+15551230001", "digest-1"),
    ),
    private val beginFailure: Throwable? = null,
    private val pendingFailure: Throwable? = null,
    private val recordFailure: Throwable? = null,
    private val markerFailure: Throwable? = null,
    private val releaseFailure: Throwable? = null,
    private val markerValue: ULong = 7uL,
    private val releaseCount: UInt = 0u,
) : RcsGroupMemberChangeCore {
    val begun = mutableListOf<String>()
    val recorded = mutableListOf<String>()
    val outcomes = mutableListOf<Pair<NativeGroupMemberChangeOutcome, NativeGroupMemberChangeRefusal?>>()
    var pendingCalls = 0

    override fun pendingJobs(): List<NativeGroupMemberChangeJob> {
        pendingCalls += 1
        pendingFailure?.let { throw it }
        return jobs
    }

    override fun begin(requestId: String): NativeGroupMemberChangeAttemptDecision {
        trace += "begin"
        begun += requestId
        beginFailure?.let { throw it }
        return decision
    }

    override fun recordOutcome(requestId: String, outcome: NativeGroupMemberChangeOutcome, reason: NativeGroupMemberChangeRefusal?) {
        trace += "record:$outcome"
        recorded += requestId
        outcomes += outcome to reason
        recordFailure?.let { throw it }
    }

    override fun beginRefresh(): ULong {
        trace += "marker"
        markerFailure?.let { throw it }
        return markerValue
    }

    override fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt {
        trace += "release:$refreshMarker:$snapshotToken"
        releaseFailure?.let { throw it }
        return releaseCount
    }
}

private class FakeMemberGo(
    private val trace: MutableList<String>,
    private val generation: Long = 7L,
    private val current: Boolean = true,
    private val currentAfterPrepare: Boolean = true,
    private val generationFailure: Throwable? = null,
    private val currentFailureAfterPrepare: Throwable? = null,
    private val prepareReply: String = "prepared",
    private val prepareFailure: Throwable? = null,
    private val commitReply: String = "done",
    private val commitFailure: Throwable? = null,
    private val commitFailureBeforeEntry: Throwable? = null,
    /** The captured lease was retired before dispatch: the adapter replies with no reply and never enters. */
    private val entryLost: Boolean = false,
    private val onPrepare: () -> Unit = {},
) : RcsGroupMemberChangeGo {
    val prepared = mutableListOf<String>()
    val commits = mutableListOf<String>()
    var commitAttempts = 0
    private var prepareDone = false

    override fun ownerGeneration(): Long {
        generationFailure?.let { throw it }
        return generation
    }

    override fun isCurrent(): Boolean {
        if (prepareDone) {
            currentFailureAfterPrepare?.let { throw it }
            return currentAfterPrepare
        }
        return current
    }

    override fun prepare(requestJson: String): String {
        trace += "prepare"
        prepared += requestJson
        prepareFailure?.let { throw it }
        prepareDone = true
        onPrepare()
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

/** Each releasable allocation returns the next counter value; a non-releasable core returns zero and writes nothing. */
private class CountingFenceCore(
    private val marker: ULong,
    private val releaseCount: UInt = 0u,
) : RcsGroupFenceCore {
    var markers = 0
    var releases = 0
    var releasable = true
    val releasedWith = mutableListOf<Pair<ULong, String>>()

    override fun beginRefresh(): ULong {
        if (!releasable) return 0uL
        markers += 1
        return marker + (markers - 1).toULong()
    }

    override fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt {
        releases += 1
        releasedWith += refreshMarker to snapshotToken
        return releaseCount
    }
}

/**
 * A gateway client the test can script: the five calls one drain pass makes are recorded and answered; anything else
 * fails the test. The generated interface is implemented with a dynamic proxy, so no native library is needed.
 */
private class FakeGatewayClient(
    private val pending: List<NativeGroupMemberChangeJob>,
    private val begin: NativeGroupMemberChangeAttemptDecision,
) {
    val calls = mutableListOf<String>()

    val client: NativeClientInterface = java.lang.reflect.Proxy.newProxyInstance(
        NativeClientInterface::class.java.classLoader,
        arrayOf(NativeClientInterface::class.java),
    ) { _, method, _ ->
        when (method.name) {
            "pendingGroupMemberChangeJobs" -> { calls += "pending"; pending }
            "beginGroupMemberChangeAttempt" -> { calls += "begin"; begin }
            "recordGroupMemberChangeOutcome" -> { calls += "record"; null }
            "beginGroupMemberChangeRefresh" -> { calls += "marker"; 0L }
            "releaseGroupMemberChangeFences" -> { calls += "release"; 0 }
            else -> throw UnsupportedOperationException(method.name)
        }
    } as NativeClientInterface

}

private fun job() = NativeGroupMemberChangeJob("request-1", "conversation-1", "g-conversation", NativeGroupMemberChangeAction.ADD, "+15551230001", "digest-1")
