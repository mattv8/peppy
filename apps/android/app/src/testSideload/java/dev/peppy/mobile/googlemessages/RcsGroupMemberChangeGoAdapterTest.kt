package dev.peppy.mobile.googlemessages

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAction
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeOutcome
import uniffi.peppy_mobile_bindings.NativeGroupMemberChangeRefusal

/**
 * The production Go adapter with its captured-lease, ownership and generation seams replaced by fakes: reply
 * mapping, lease retirement at commit entry, and interruption.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsGroupMemberChangeGoAdapterTest {
    private val lease = LinkHandleLease(FakeHandle(), 3L)

    @Test fun `replies are read as codes and malformed replies read as no reply`() {
        val cases = mapOf(
            "{\"code\":\"prepared\"}" to "prepared",
            "not json" to "",
            "[]" to "",
            "{}" to "",
            "" to "",
        )
        for ((reply, expected) in cases) {
            val adapter = adapter(FakeHandle(prepareReply = reply))
            assertEquals("reply <$reply>", expected, adapter.prepare("{}"))
        }
    }

    @Test fun `a malformed commit reply reads as no reply after the commit was entered`() {
        var entered = 0
        val adapter = adapter(FakeHandle(commitReply = "garbage"))
        assertEquals("", adapter.commit("{}") { entered += 1 })
        assertEquals(1, entered)
    }

    @Test fun `a lease retired before dispatch never enters the commit and reads as no reply`() {
        var entered = 0
        val handle = FakeHandle()
        val adapter = adapter(handle, captureOpen = { false })
        assertEquals("", adapter.commit("{}") { entered += 1 })
        assertEquals(0, entered)
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `a commit that is entered and then interrupted propagates the interrupt`() {
        var entered = 0
        val adapter = adapter(FakeHandle(commitThrows = InterruptedException("synthetic")))
        try {
            adapter.commit("{}") { entered += 1 }
            throw AssertionError("interrupt should propagate")
        } catch (expected: InterruptedException) {
            assertEquals(1, entered)
        }
    }

    @Test fun `a lease lost between prepare and commit records not done as link unavailable with no commit call`() {
        var captureOpen = true
        val handle = FakeHandle(onPrepare = { captureOpen = false })
        val core = FakeAdapterCore(mutableListOf())
        RcsGroupMemberChangeCoordinator(adapter(handle, captureOpen = { captureOpen }), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE), core.outcomes.take(1))
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `a retired owner before prepare records link unavailable and never reaches the handle`() {
        val handle = FakeHandle()
        val core = FakeAdapterCore(mutableListOf())
        RcsGroupMemberChangeCoordinator(adapter(handle, owned = false), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(NativeGroupMemberChangeOutcome.NOT_DONE, core.outcomes.first().first)
        assertEquals(NativeGroupMemberChangeRefusal.LINK_UNAVAILABLE, core.outcomes.first().second)
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `an interrupted commit records unknown once and the next job begins nothing`() {
        val handle = FakeHandle(commitThrows = InterruptedException("synthetic"))
        val core = FakeAdapterCore(mutableListOf())
        try {
            // An entered commit refreshes afterwards; this scan proves nothing, so nothing is released.
            RcsGroupMemberChangeCoordinator(adapter(handle), core, scan = { RcsGroupScan(indexReady = true, ingested = false, snapshotToken = null) }, wakeSends = {}).drain()
            assertEquals(listOf(NativeGroupMemberChangeOutcome.UNKNOWN to null), core.outcomes)
            assertEquals(listOf("request-1"), core.begun)
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `a malformed prepare reply refuses without any commit`() {
        val handle = FakeHandle(prepareReply = "not json")
        val core = FakeAdapterCore(mutableListOf())
        RcsGroupMemberChangeCoordinator(adapter(handle), core, scan = { error("no scan") }, wakeSends = {}).drain()

        assertEquals(listOf(NativeGroupMemberChangeOutcome.NOT_DONE to NativeGroupMemberChangeRefusal.REJECTED), core.outcomes.take(1))
        assertEquals(0, handle.commitCalls)
    }

    private fun adapter(
        handle: FakeHandle,
        owned: Boolean = true,
        captureOpen: () -> Boolean = { true },
    ) = RcsGroupMemberChangeGoAdapter(
        lease = lease,
        captured = { _, operation -> if (captureOpen()) operation(handle) else null },
        owns = { owned },
        generation = { 3L },
    )
}

private class FakeAdapterCore(private val trace: MutableList<String>) : RcsGroupMemberChangeCore {
    val begun = mutableListOf<String>()
    val outcomes = mutableListOf<Pair<NativeGroupMemberChangeOutcome, NativeGroupMemberChangeRefusal?>>()
    private val job = NativeGroupMemberChangeJob("request-1", "conversation-1", "g-conversation", NativeGroupMemberChangeAction.ADD, "+15551230001", "digest-1")

    override fun pendingJobs(): List<NativeGroupMemberChangeJob> = listOf(job, job.copy(requestId = "request-2"))

    override fun begin(requestId: String): NativeGroupMemberChangeAttemptDecision {
        begun += requestId
        return NativeGroupMemberChangeAttemptDecision.Proceed(job.copy(requestId = requestId))
    }

    override fun recordOutcome(requestId: String, outcome: NativeGroupMemberChangeOutcome, reason: NativeGroupMemberChangeRefusal?) {
        trace += "record:$outcome"
        outcomes += outcome to reason
    }

    override fun beginRefresh(): ULong {
        trace += "marker"
        return 1uL
    }

    override fun releaseFences(refreshMarker: ULong, snapshotToken: String): UInt = 0u
}

private class FakeHandle(
    private val prepareReply: String = "{\"code\":\"prepared\"}",
    private val commitReply: String = "{\"code\":\"done\"}",
    private val commitThrows: Throwable? = null,
    private val onPrepare: () -> Unit = {},
) : LinkHandle {
    var commitCalls = 0

    override fun pair(cookiesJson: ByteArray) = Unit
    override fun relink() = Unit
    override fun run() = Unit
    override fun checkHealth(): Long = 0L
    override fun unlink() = Unit
    override fun stop() = Unit
    override fun close() = Unit
    override fun status(): String = "{}"
    override fun prepareGroupMemberChange(requestJson: String): String {
        onPrepare()
        return prepareReply
    }
    override fun commitPreparedGroupMemberChange(requestJson: String): String {
        commitCalls += 1
        commitThrows?.let { throw it }
        return commitReply
    }
}
