package dev.peppy.mobile.gateway

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.peppy_mobile_bindings.NativeClientInterface

class RevokedProducerRetirementTest {
    @Test fun `retirement runs when a phone rule holds every command the listing hides`() {
        var reads = 0
        var retirements = 0
        val listed = revocationCheckedCandidates(
            read = { reads++; emptyList<String>() },
            retire = { retirements++; true },
            client = fenceClient(held = true),
            nowMs = 1L,
        )

        assertEquals(1, retirements)
        assertEquals(2, reads)
        assertTrue(listed.isEmpty())
    }

    @Test fun `an empty listing with no held work does not retire`() {
        var retirements = 0
        var reads = 0
        val fence = FenceCalls()
        revocationCheckedCandidates(
            read = { reads++; emptyList<String>() },
            retire = { retirements++; true },
            client = fenceClient(held = false, calls = fence),
            nowMs = 1L,
        )

        assertEquals(0, retirements)
        assertEquals(1, reads)
        assertEquals(1, fence.count)
    }

    @Test fun `a retirement that cannot run keeps the first listing`() {
        var reads = 0
        val listed = revocationCheckedCandidates(
            read = { reads++; listOf("held-by-rule") },
            retire = { false },
            client = fenceClient(held = true),
            nowMs = 1L,
        )

        assertEquals(listOf("held-by-rule"), listed)
        assertEquals(1, reads)
    }

    @Test fun `a non-empty listing retires without asking the fence`() {
        var retirements = 0
        val fence = FenceCalls()
        revocationCheckedCandidates(
            read = { listOf("pending") },
            retire = { retirements++; true },
            client = fenceClient(held = true, calls = fence),
            nowMs = 1L,
        )

        assertEquals(1, retirements)
        assertEquals(0, fence.count)
    }

    @Test fun `a check is due for a listing or for a held command and for neither otherwise`() {
        assertTrue(retirementCheckDue(listed = true, client = fenceClient(held = false), nowMs = 1L))
        assertTrue(retirementCheckDue(listed = false, client = fenceClient(held = true), nowMs = 1L))
        assertFalse(retirementCheckDue(listed = false, client = fenceClient(held = false), nowMs = 1L))
    }

    @Test fun `a check due through the fence asks the fence at the given time`() {
        val fence = FenceCalls()
        assertTrue(retirementCheckDue(listed = false, client = fenceClient(held = true, calls = fence), nowMs = 42L))
        assertEquals(1, fence.count)
        assertEquals(42L, fence.lastNowMs)
    }

    @Test fun `no revoked writer means no retirement call`() {
        var calls = 0
        retireRevokedWriters(revoked = emptyList()) { calls++ }
        assertEquals(0, calls)
    }

    @Test fun `a pass reads the roster at most once however many steps ask`() {
        var reads = 0
        val roster = PassRevokedRoster { reads++; RevokedRoster.Checked(listOf("writer")) }
        assertEquals(RevokedRoster.Checked(listOf("writer")), roster.get())
        assertEquals(RevokedRoster.Checked(listOf("writer")), roster.get())
        assertEquals(1, reads)
    }

    @Test fun `a revoked writer is retired with its ids`() {
        var retiredIds: List<String>? = null
        retireRevokedWriters(revoked = listOf("writer-a")) { retiredIds = it }
        assertEquals(listOf("writer-a"), retiredIds)
    }

    private class FenceCalls {
        var count = 0
        var lastNowMs = -1L
    }

    /** A real `NativeClientInterface` proxy that answers only the fence, so the test sees exactly that call. */
    private fun fenceClient(held: Boolean, calls: FenceCalls = FenceCalls()): NativeClientInterface =
        java.lang.reflect.Proxy.newProxyInstance(
            NativeClientInterface::class.java.classLoader,
            arrayOf(NativeClientInterface::class.java),
        ) { _, method, args ->
            check(method.name == "phoneRulesFenceAny") { "unexpected ${method.name}" }
            calls.count++
            calls.lastNowMs = args[0] as Long
            held
        } as NativeClientInterface
}
