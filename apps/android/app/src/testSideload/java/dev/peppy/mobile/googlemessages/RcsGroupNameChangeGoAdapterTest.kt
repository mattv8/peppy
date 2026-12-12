package dev.peppy.mobile.googlemessages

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

/**
 * The production rename Go adapter with its captured-lease, ownership and generation seams replaced by fakes: lease
 * capture, lost-lease entry refusal, reply parsing, and interruption.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsGroupNameChangeGoAdapterTest {
    private val lease = LinkHandleLease(NameAdapterHandle(), 3L)

    @Test fun `the captured lease supplies the owner generation and the current-owner check`() {
        val adapter = RcsGroupNameChangeGoAdapter(
            lease = lease,
            captured = { _, _ -> "{}" },
            owns = { true },
            generation = { 5L },
        )
        assertEquals(5L, adapter.ownerGeneration())
        assertTrue(adapter.isCurrent())
    }

    @Test fun `a lost owner reads as generation zero and not current`() {
        val adapter = RcsGroupNameChangeGoAdapter(lease = lease, captured = { _, _ -> null }, owns = { false }, generation = { null })
        assertEquals(0L, adapter.ownerGeneration())
        assertFalse(adapter.isCurrent())
    }

    @Test fun `replies are read as codes and malformed replies read as no reply`() {
        val cases = mapOf(
            "{\"code\":\"prepared\"}" to "prepared",
            "{\"code\":\"busy\"}" to "busy",
            "not json" to "",
            "[]" to "",
            "{}" to "",
            "" to "",
        )
        for ((reply, expected) in cases) {
            val adapter = adapter(NameAdapterHandle(prepareReply = reply))
            assertEquals("reply <$reply>", expected, adapter.prepare("{}"))
        }
    }

    @Test fun `a malformed commit reply reads as no reply after the commit was entered`() {
        var entered = 0
        val adapter = adapter(NameAdapterHandle(commitReply = "garbage"))
        assertEquals("", adapter.commit("{}") { entered += 1 })
        assertEquals(1, entered)
    }

    @Test fun `a lease retired before dispatch never enters the commit and reads as no reply`() {
        var entered = 0
        val handle = NameAdapterHandle()
        val adapter = adapter(handle, captureOpen = { false })
        assertEquals("", adapter.commit("{}") { entered += 1 })
        assertEquals(0, entered)
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `a commit that is entered and then interrupted propagates the interrupt`() {
        var entered = 0
        val adapter = adapter(NameAdapterHandle(commitThrows = InterruptedException("synthetic")))
        try {
            adapter.commit("{}") { entered += 1 }
            throw AssertionError("interrupt should propagate")
        } catch (expected: InterruptedException) {
            assertEquals(1, entered)
        }
    }

    @Test fun `a lease lost between prepare and commit records link unavailable with no commit call`() {
        var captureOpen = true
        val handle = NameAdapterHandle(onPrepare = { captureOpen = false })
        val core = NameAdapterCore()
        RcsGroupNameChangeCoordinator(adapter(handle, captureOpen = { captureOpen }), core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = GroupNameUploadLatch()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.LINK_UNAVAILABLE), core.outcomes.take(1))
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `a retired owner before prepare records link unavailable and never reaches the handle`() {
        val handle = NameAdapterHandle()
        val core = NameAdapterCore()
        RcsGroupNameChangeCoordinator(adapter(handle, owned = false), core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = GroupNameUploadLatch()).drain()

        assertEquals(NativeGroupNameChangeOutcome.NOT_DONE, core.outcomes.first().first)
        assertEquals(NativeGroupNameChangeRefusal.LINK_UNAVAILABLE, core.outcomes.first().second)
        assertEquals(0, handle.commitCalls)
    }

    @Test fun `an interrupted commit records unknown once and the drain begins nothing further`() {
        val handle = NameAdapterHandle(commitThrows = InterruptedException("synthetic"))
        val core = NameAdapterCore()
        try {
            RcsGroupNameChangeCoordinator(adapter(handle), core, reconcileSnapshot = { error("no reconcile after unknown") }, uploadLatch = GroupNameUploadLatch()).drain()
            assertEquals(listOf(NativeGroupNameChangeOutcome.UNKNOWN to null), core.outcomes)
            assertEquals(listOf("request-1"), core.begun)
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `a malformed prepare reply refuses without any commit`() {
        val handle = NameAdapterHandle(prepareReply = "not json")
        val core = NameAdapterCore()
        RcsGroupNameChangeCoordinator(adapter(handle), core, reconcileSnapshot = { error("no reconcile") }, uploadLatch = GroupNameUploadLatch()).drain()

        assertEquals(listOf(NativeGroupNameChangeOutcome.NOT_DONE to NativeGroupNameChangeRefusal.REJECTED), core.outcomes.take(1))
        assertEquals(0, handle.commitCalls)
    }

    private fun adapter(
        handle: NameAdapterHandle,
        owned: Boolean = true,
        captureOpen: () -> Boolean = { true },
    ) = RcsGroupNameChangeGoAdapter(
        lease = lease,
        captured = { _, operation -> if (captureOpen()) operation(handle) else null },
        owns = { owned },
        generation = { 3L },
    )
}

private class NameAdapterCore : RcsGroupNameChangeCore {
    val begun = mutableListOf<String>()
    val outcomes = mutableListOf<Pair<NativeGroupNameChangeOutcome, NativeGroupNameChangeRefusal?>>()
    private val job = NativeGroupNameChangeJob("request-1", "conversation-1", "g-conversation", "Weekend plans")

    override fun settleInterrupted() = Unit

    override fun pendingJobs(): List<NativeGroupNameChangeJob> = listOf(job, job.copy(requestId = "request-2"))

    override fun begin(requestId: String): NativeGroupNameChangeAttemptDecision {
        begun += requestId
        return NativeGroupNameChangeAttemptDecision.Proceed(job.copy(requestId = requestId))
    }

    override fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?) {
        outcomes += outcome to reason
    }
}

private class NameAdapterHandle(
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
    override fun prepareGroupRename(requestJson: String): String {
        onPrepare()
        return prepareReply
    }
    override fun commitPreparedGroupRename(requestJson: String): String {
        commitCalls += 1
        commitThrows?.let { throw it }
        return commitReply
    }
}
