package dev.peppy.mobile.googlemessages

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeRcsReadAttemptDecision
import uniffi.peppy_mobile_bindings.NativeRcsReadOutcome

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsReadCoordinatorTest {
    @Test fun `each of the eight Go codes maps to its outcome and finishes the permit token once`() {
        val cases = listOf(
            "marked" to NativeRcsReadOutcome.MARKED,
            "already_read" to NativeRcsReadOutcome.ALREADY_READ,
            "not_latest" to NativeRcsReadOutcome.NOT_LATEST,
            "not_latest_from_me" to NativeRcsReadOutcome.NOT_LATEST_FROM_ME,
            "rejected" to NativeRcsReadOutcome.REJECTED,
            "busy" to NativeRcsReadOutcome.BUSY,
            "unavailable" to NativeRcsReadOutcome.UNAVAILABLE,
            "outcome_unknown" to NativeRcsReadOutcome.OUTCOME_UNKNOWN,
        )
        for ((code, outcome) in cases) {
            val go = FakeReadGo(reply = replyFor(code))
            val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 42L)))
            RcsReadCoordinator(go, core, { true }).drain()
            assertEquals(code, listOf(Finish("conversation-1", 42L, outcome)), core.finishes)
            assertEquals(code, 1, go.requests.size)
        }
    }

    @Test fun `an unrecognised reply code finishes as an unknown outcome`() {
        val go = FakeReadGo(reply = replyFor("something_new"))
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 9L)))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(listOf(Finish("conversation-1", 9L, NativeRcsReadOutcome.OUTCOME_UNKNOWN)), core.finishes)
    }

    @Test fun `wait and dropped decisions skip Go without a finish`() {
        val go = FakeReadGo()
        val core = FakeReadCore(
            listOf("waiting", "dropped"),
            mapOf("waiting" to NativeRcsReadAttemptDecision.Wait, "dropped" to NativeRcsReadAttemptDecision.Dropped),
        )
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(listOf("waiting", "dropped"), core.begun)
        assertEquals(emptyList<String>(), go.requests)
        assertEquals(emptyList<Finish>(), core.finishes)
    }

    @Test fun `the Go request carries the permit ids and the owner generation read once for the batch`() {
        val go = FakeReadGo(generations = listOf(7L))
        val core = FakeReadCore(
            listOf("conversation-1"),
            mapOf("conversation-1" to permit(latest = listOf("m1", "m2"))),
        )
        RcsReadCoordinator(go, core, { true }).drain()
        val request = JSONObject(go.requests.single())
        assertEquals("conversation-1", request.getString("google_conversation_id"))
        val latest = request.getJSONArray("accepted_latest_ids")
        assertEquals(listOf("m1", "m2"), List(latest.length()) { latest.getString(it) })
        assertEquals(7L, request.getLong("owner_generation"))
    }

    @Test fun `a rollover between the generation read and the Go call sends the generation read first`() {
        val go = FakeReadGo(generations = listOf(7L, 8L))
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit()))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(1, go.generationReads)
        assertEquals(7L, JSONObject(go.requests.single()).getLong("owner_generation"))
    }

    @Test fun `the batch stops after the first busy, unavailable, or unknown outcome`() {
        for (code in listOf("busy", "unavailable", "outcome_unknown")) {
            val go = FakeReadGo(reply = replyFor(code))
            val core = FakeReadCore(
                listOf("first", "second", "third"),
                mapOf(
                    "first" to permit("first", 1L),
                    "second" to permit("second", 2L),
                    "third" to permit("third", 3L),
                ),
            )
            RcsReadCoordinator(go, core, { true }).drain()
            assertEquals(code, listOf("first"), core.begun)
            assertEquals(code, 1, go.requests.size)
            assertEquals(code, 1, core.finishes.size)
        }
    }

    @Test fun `marked and already read keep the batch going`() {
        for (code in listOf("marked", "already_read")) {
            val go = FakeReadGo(reply = replyFor(code))
            val core = FakeReadCore(
                listOf("first", "second"),
                mapOf("first" to permit("first", 1L), "second" to permit("second", 2L)),
            )
            RcsReadCoordinator(go, core, { true }).drain()
            assertEquals(code, listOf("first", "second"), core.begun)
            assertEquals(code, 2, go.requests.size)
        }
    }

    @Test fun `a refused call before the bridge is entered finishes unavailable once and sends nothing`() {
        val go = FakeReadGo(reply = null)
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 6L)))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(listOf(Finish("conversation-1", 6L, NativeRcsReadOutcome.UNAVAILABLE)), core.finishes)
    }

    @Test fun `a lease lost after the permit but before the call finishes unavailable without calling Go`() {
        val go = FakeReadGo(laterCurrent = false)
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 6L)))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(emptyList<String>(), go.requests)
        assertEquals(listOf(Finish("conversation-1", 6L, NativeRcsReadOutcome.UNAVAILABLE)), core.finishes)
    }

    @Test fun `a throw from inside the Go call finishes unknown once and is not retried`() {
        val go = FakeReadGo(failure = IllegalStateException("synthetic"))
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 5L)))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(listOf(Finish("conversation-1", 5L, NativeRcsReadOutcome.OUTCOME_UNKNOWN)), core.finishes)
        assertEquals(1, go.requests.size)
    }

    @Test fun `an unreadable reply once the call was entered finishes unknown`() {
        val go = FakeReadGo(reply = "not json")
        val core = FakeReadCore(listOf("conversation-1"), mapOf("conversation-1" to permit(token = 8L)))
        RcsReadCoordinator(go, core, { true }).drain()
        assertEquals(listOf(Finish("conversation-1", 8L, NativeRcsReadOutcome.OUTCOME_UNKNOWN)), core.finishes)
    }

    @Test fun `no owner generation, a stale owner, or a closed gate makes no core call`() {
        val withoutOwner = FakeReadCore(listOf("conversation-1"))
        RcsReadCoordinator(FakeReadGo(generations = listOf(0L)), withoutOwner, { true }).drain()
        assertEquals(0, withoutOwner.pendingCalls)

        val notCurrent = FakeReadCore(listOf("conversation-1"))
        RcsReadCoordinator(FakeReadGo(current = false), notCurrent, { true }).drain()
        assertEquals(0, notCurrent.pendingCalls)

        val gateClosed = FakeReadCore(listOf("conversation-1"))
        val go = FakeReadGo()
        RcsReadCoordinator(go, gateClosed, { false }).drain()
        assertEquals(0, gateClosed.pendingCalls)
        assertEquals(emptyList<String>(), go.requests)
    }

    @Test fun `the host gate is checked before core, and a closed gate yields no candidates`() {
        var pendingCalls = 0
        assertEquals(
            emptyList<String>(),
            rcsReadPassCandidates(permitted = { false }, pending = { pendingCalls += 1; listOf("c") }, token = "token"),
        )
        assertEquals(0, pendingCalls)
    }

    @Test fun `an open gate with an empty core yields no candidates`() {
        assertEquals(
            emptyList<String>(),
            rcsReadPassCandidates(permitted = { true }, pending = { emptyList<String>() }, token = "token"),
        )
    }

    @Test fun `an open gate with pending effects yields one pass token`() {
        assertEquals(
            listOf("token"),
            rcsReadPassCandidates(permitted = { true }, pending = { listOf("c", "d") }, token = "token"),
        )
    }

    private fun replyFor(code: String?): String? = code?.let { """{"code":"$it"}""" }

    private fun permit(
        id: String = "conversation-1",
        token: Long = 42L,
        latest: List<String> = listOf("m-latest"),
    ) = NativeRcsReadAttemptDecision.Permit(id, latest, token)
}

private data class Finish(val id: String, val token: Long, val outcome: NativeRcsReadOutcome)

private class FakeReadCore(
    private val pending: List<String>,
    private val decisions: Map<String, NativeRcsReadAttemptDecision> = emptyMap(),
) : RcsReadCore {
    var pendingCalls = 0
    val begun = mutableListOf<String>()
    val finishes = mutableListOf<Finish>()

    override fun pending(nowMs: Long): List<String> {
        pendingCalls += 1
        return pending
    }

    override fun begin(googleConversationId: String, nowMs: Long): NativeRcsReadAttemptDecision {
        begun += googleConversationId
        return decisions[googleConversationId] ?: NativeRcsReadAttemptDecision.Wait
    }

    override fun finish(googleConversationId: String, attemptToken: Long, outcome: NativeRcsReadOutcome) {
        finishes += Finish(googleConversationId, attemptToken, outcome)
    }
}

private class FakeReadGo(
    private val generations: List<Long> = listOf(7L),
    private val current: Boolean = true,
    private val laterCurrent: Boolean = current,
    private val reply: String? = """{"code":"marked"}""",
    private val failure: Throwable? = null,
) : RcsReadGo {
    val requests = mutableListOf<String>()
    var generationReads = 0
    private var currentCalls = 0

    override fun ownerGeneration(): Long {
        generationReads += 1
        return generations[minOf(generationReads - 1, generations.lastIndex)]
    }

    /** The first check is the batch start; every later check is the attempt's pre-call check. */
    override fun isCurrent(): Boolean {
        currentCalls += 1
        return if (currentCalls == 1) current else laterCurrent
    }

    override fun markConversationRead(requestJson: String): String? {
        requests += requestJson
        failure?.let { throw it }
        return reply
    }
}
