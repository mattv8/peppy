package dev.peppy.mobile.googlemessages

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GroupCarrierRouteBudgetTest {
    private var now = 0L
    private fun budget(credits: Int = 2, cap: Int = 2) =
        GroupCarrierRouteBudget({ now }, initialCredits = credits, refillIntervalMs = 100, maxTracked = cap)

    @Test fun `unknown commands have initial credits and are tracked only by spend`() {
        val budget = budget(cap = 1)
        assertTrue(budget.admits("a"))
        assertTrue(budget.admits("b"))
        assertTrue(budget.spend("a"))
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("a"))
        assertFalse(budget.admits("b"))
    }

    @Test fun `a fully refunded probe holds no slot in a bounded map`() {
        val budget = budget(credits = 2, cap = 1)
        assertTrue(budget.spend("a"))
        budget.refund("a")
        assertTrue(budget.admits("b"))
        assertTrue(budget.spend("b"))
    }

    @Test fun `a refunded probe gives its credit back`() {
        val budget = budget()
        assertTrue(budget.spend("a"))
        budget.refund("a")
        assertTrue(budget.spend("a"))
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("a"))
    }

    @Test fun `spend consumes a credit and stamps every probe`() {
        val budget = budget()
        assertTrue(budget.spend("a"))
        now = 50
        assertTrue(budget.spend("a"))
        now = 149
        budget.proofBlocked(setOf("a"))
        assertFalse(budget.admits("a"))
        now = 150
        budget.proofBlocked(setOf("a"))
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("a"))
    }

    @Test fun `admits does not track or spend`() {
        val budget = budget(credits = 1, cap = 1)
        assertTrue(budget.admits("a"))
        assertTrue(budget.admits("a"))
        assertTrue(budget.spend("b"))
        assertFalse(budget.admits("a"))
        assertFalse(budget.admits("b"))
    }

    @Test fun `capacity refuses new commands without evicting exhausted entries`() {
        val budget = budget(credits = 1, cap = 1)
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("b"))
        assertFalse(budget.admits("a"))
        budget.retainPending(setOf("a", "b"))
        assertFalse(budget.admits("b"))
    }

    @Test fun `proof blocked refills exactly one credit at the last probe boundary`() {
        val budget = budget()
        assertTrue(budget.spend("a"))
        now = 20
        assertTrue(budget.spend("a"))
        now = 119
        budget.proofBlocked(setOf("a"))
        assertFalse(budget.admits("a"))
        now = 120
        budget.proofBlocked(setOf("a"))
        budget.proofBlocked(setOf("a"))
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("a"))
    }

    @Test fun `proof blocked does not raise nonzero balance or track an unknown command`() {
        val budget = budget(cap = 2)
        assertTrue(budget.spend("a"))
        now = 100
        budget.proofBlocked(setOf("a", "unknown"))
        assertTrue(budget.spend("a"))
        assertFalse(budget.spend("a"))
        assertTrue(budget.spend("other"))
    }

    @Test fun `retain pending preserves exhausted pending entries and removes others`() {
        val budget = budget(credits = 1, cap = 2)
        assertTrue(budget.spend("keep"))
        assertTrue(budget.spend("remove"))
        budget.retainPending(setOf("keep"))
        assertFalse(budget.admits("keep"))
        assertTrue(budget.spend("new"))
        assertFalse(budget.admits("remove"))
    }
}
