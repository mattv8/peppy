package dev.peppy.mobile.googlemessages

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.assertThrows
import org.junit.Test
import uniffi.peppy_mobile_bindings.NativeGroupCarrierRouteProbe
import uniffi.peppy_mobile_bindings.NativePendingGroupCarrierRoute

class GroupCarrierRouteWiringTest {
    @Test fun `interrupted execution preserves interrupt without callbacks`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        var handoffs = 0
        var retries = 0
        try {
            assertThrows(InterruptedException::class.java) {
                runGroupCarrierRoute(RcsNativeCommand("group", "chat", "", "sim"), budget,
                    { throw InterruptedException() }, { handoffs++ }, { retries++ })
            }
            assertTrue(Thread.currentThread().isInterrupted)
            assertEquals(0, handoffs)
            assertEquals(0, retries)
            assertTrue(budget.spend("group"))
            assertTrue(budget.spend("group"))
            assertFalse(budget.spend("group"))
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `interrupted listing preserves interrupt`() {
        try {
            assertThrows(InterruptedException::class.java) {
                pendingGroupCarrierRouteForBatch(Unit, { true }, { "sim" }, 5L) { _, _, _ ->
                    throw InterruptedException()
                }
            }
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `execution exception retries while credit remains`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        var retries = 0
        runGroupCarrierRoute(RcsNativeCommand("group", "chat", "", "sim"), budget,
            { error("setup failed") }, { error("unexpected handoff") }, { retries++ })
        assertEquals(1, retries)
    }

    @Test fun `route read exception leaves listing unavailable`() {
        val pending = pendingGroupCarrierRouteForBatch(Unit, { true }, { error("route failed") }, 5L) { _, _, _ ->
            error("listing must not run")
        }
        assertEquals(null, pending)
    }
    @Test fun `selection skips exhausted probes and appends only one`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        repeat(3) { assertTrue(budget.spend("first")) }
        val ordinary = RcsNativeCommand("ordinary", "chat", "person")
        val probes = NativePendingGroupCarrierRoute(listOf(
            NativeGroupCarrierRouteProbe("first", "one", "sim"),
            NativeGroupCarrierRouteProbe("second", "two", "sim"),
            NativeGroupCarrierRouteProbe("third", "three", "sim"),
        ), 0u)
        val result = appendGroupCarrierRouteProbe(listOf(ordinary), budget, probes) { _, _ -> error("unexpected record") }
        assertEquals(listOf(ordinary, RcsNativeCommand("second", "two", "", "sim")), result)
    }

    @Test fun `listing failure leaves native candidates unchanged without diagnostics`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        val ordinary = listOf(RcsNativeCommand("ordinary", "chat", "person"))
        val pending = pendingGroupCarrierRouteForBatch(Unit, { true }, { "sim" }, 5L) { _, _, _ ->
            error("listing failed")
        }
        val result = if (pending == null) ordinary else appendGroupCarrierRouteProbe(ordinary, budget, pending) { _, _ -> error("unexpected record") }
        assertEquals(ordinary, result)
    }

    @Test fun `route outcomes spend budget and bound retries`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        val command = RcsNativeCommand("group", "chat", "", "sim")
        var executed = 0
        var urgent = 0
        var retries = 0
        repeat(4) {
            runGroupCarrierRoute(command, budget, { executed++; RcsNativeSendOutcome.REFUSED }, { urgent++ }, { retries++ })
        }
        assertEquals(3, executed)
        assertEquals(2, retries)
        assertEquals(0, urgent)
        val probes = NativePendingGroupCarrierRoute(listOf(NativeGroupCarrierRouteProbe("group", "chat", "sim")), 0u)
        val records = mutableListOf<String>()
        assertTrue(appendGroupCarrierRouteProbe(emptyList(), budget, probes) { reason, _ -> records += reason }.isEmpty())
        assertEquals(listOf("carrier_route_budget"), records)
    }

    @Test fun `a held first probe does not occupy the only tracked slot for a second command`() {
        val budget = GroupCarrierRouteBudget({ 0L }, maxTracked = 1)
        var executed = 0
        runGroupCarrierRoute(RcsNativeCommand("first", "chat", "", "sim"), budget, { RcsNativeSendOutcome.HELD }, { }, { })
        runGroupCarrierRoute(RcsNativeCommand("second", "chat", "", "sim"), budget, { executed++; RcsNativeSendOutcome.REFUSED }, { }, { })

        assertEquals(1, executed)
    }

    @Test fun `a held route probe restores its probe budget and arms no retry or handoff`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        var urgent = 0
        var retries = 0
        val command = RcsNativeCommand("group", "chat", "", "sim")
        runGroupCarrierRoute(command, budget, { RcsNativeSendOutcome.HELD }, { urgent++ }, { retries++ })
        assertEquals(0, urgent)
        assertEquals(0, retries)
        repeat(3) { assertTrue(budget.spend("group")) }
        assertFalse(budget.spend("group"))
    }

    @Test fun `route success requests handoff without retry`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        var urgent = 0
        var retries = 0
        val command = RcsNativeCommand("group", "chat", "", "sim")
        runGroupCarrierRoute(command, budget, { RcsNativeSendOutcome.CARRIER_ONLY }, { urgent++ }, { retries++ })
        assertEquals(1, urgent)
        assertEquals(0, retries)
        assertTrue(budget.spend("group"))
        assertTrue(budget.spend("group"))
        assertFalse(budget.spend("group"))
    }

    @Test fun `only group mms reads route and passes subscription and time to listing`() {
        var reads = 0
        val calls = mutableListOf<Pair<String, Long>>()
        val result = NativePendingGroupCarrierRoute(emptyList(), 0u)
        fun list(transport: String, recipients: Int, route: String?) = pendingGroupCarrierRouteForBatch(
            "client",
            { transport == "mms" && recipients >= 2 },
            { reads++; route },
            42L,
            { client, subscriptionId, nowMs ->
                assertEquals("client", client)
                calls += subscriptionId to nowMs
                result
            },
        )
        assertEquals(null, list("sms", 1, "sim"))
        assertEquals(null, list("mms", 1, "sim"))
        assertEquals(0, reads)
        assertEquals(null, list("mms", 2, null))
        assertEquals(result, list("mms", 2, "sim"))
        assertEquals(2, reads)
        assertEquals(listOf("sim" to 42L), calls)
    }

    @Test fun `appends first admitted probe last and records unproven`() {
        val budget = GroupCarrierRouteBudget({ 0L })
        val ordinary = RcsNativeCommand("ordinary", "conversation", "recipient")
        val records = mutableListOf<Pair<String, Long>>()
        val result = appendGroupCarrierRouteProbe(
            listOf(ordinary), budget,
            NativePendingGroupCarrierRoute(listOf(NativeGroupCarrierRouteProbe("group", "chat", "sim")), 2u),
            { reason, count -> records += reason to count },
        )
        assertEquals(listOf(ordinary, RcsNativeCommand("group", "chat", "", "sim")), result)
        assertEquals(listOf("group_unproven" to 2L), records)
    }
}
