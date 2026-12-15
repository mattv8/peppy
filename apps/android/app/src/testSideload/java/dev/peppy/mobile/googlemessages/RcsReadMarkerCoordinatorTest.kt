package dev.peppy.mobile.googlemessages

import java.util.concurrent.atomic.AtomicInteger
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeRcsReadMarker
import uniffi.peppy_mobile_bindings.NativeRcsReadMarkerReport

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsReadMarkerCoordinatorTest {
    @Test fun `an accepted page is confirmed with exactly the markers received and enqueues one gateway pass`() {
        val go = FakeMarkerGo(listOf(page("a" to 10L, "b" to 20L)))
        val core = FakeMarkerCore(listOf(report(marked = 2, accepted = true)))
        val enqueues = AtomicInteger()
        coordinator(go, core, enqueue = { enqueues.incrementAndGet() }).run()

        assertEquals(listOf(listOf("a" to 10L, "b" to 20L)), core.applied.map(::pairs))
        assertEquals(listOf(listOf("a" to 10L, "b" to 20L)), go.confirms.map(::confirmedPairs))
        assertEquals(1, enqueues.get())
    }

    @Test fun `the confirmation echoes the generation of the page it confirms`() {
        val generation = 9_007_199_254_740_993L
        val go = FakeMarkerGo(listOf(page("a" to 10L, generation = generation)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        coordinator(go, core).run()

        assertEquals(generation, JSONObject(go.confirms.single()).getLong("owner_generation"))
    }

    @Test fun `a page without a valid generation is rejected as malformed`() {
        val withoutGeneration = """{"code":"ok","more":false,"markers":[{"google_conversation_id":"a","read_through_ms":5}]}"""
        val invalid = listOf(
            withoutGeneration,
            withoutGeneration.replace("\"ok\",", "\"ok\",\"generation\":0,"),
            withoutGeneration.replace("\"ok\",", "\"ok\",\"generation\":-1,"),
            withoutGeneration.replace("\"ok\",", "\"ok\",\"generation\":\"1\","),
            withoutGeneration.replace("\"ok\",", "\"ok\",\"generation\":1.5,"),
            withoutGeneration.replace("\"ok\",", "\"ok\",\"generation\":true,"),
        )
        for (reply in invalid) {
            val go = FakeMarkerGo(listOf(reply))
            val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
            coordinator(go, core).run()
            // A link event may still take one empty core step; no marker from a malformed page is applied.
            assertTrue(reply, core.applied.all { it.isEmpty() })
            assertEquals(reply, emptyList<String>(), go.confirms)
        }
    }

    @Test fun `a confirmation answered unavailable stops the run without another apply`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L, more = true)), confirmCode = "unavailable")
        val core = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        val coordinator = coordinator(go, core)
        coordinator.run()

        assertEquals(1, core.applied.size)
        assertEquals(1, go.confirms.size)
        assertFalse(coordinator.sweepPending)
    }

    @Test fun `a refused page is never confirmed, stops the loop, and leaves the sweep flag false even with Go more`() {
        val go = FakeMarkerGo(listOf(page("a" to 10L, more = true)))
        val core = FakeMarkerCore(listOf(report(accepted = false)))
        val enqueues = AtomicInteger()
        val coordinator = coordinator(go, core, enqueue = { enqueues.incrementAndGet() })
        coordinator.run()

        assertEquals(1, core.applied.size)
        assertEquals(emptyList<String>(), go.confirms)
        assertEquals(0, enqueues.get())
        assertFalse(coordinator.sweepPending)
    }

    @Test fun `a cap reached with accepted pages leaves the flag true and publishes it before the enqueue`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L, more = true)))
        val core = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        val events = mutableListOf<String>()
        val coordinator = coordinator(
            go, core,
            enqueue = { events += "enqueue" },
            publish = { events += "publish:$it" },
        )
        coordinator.run()

        assertEquals(5, core.applied.size)
        assertEquals(5, go.confirms.size)
        assertTrue(coordinator.sweepPending)
        assertEquals(listOf("publish:true", "enqueue"), events)
    }

    @Test fun `a later run that finishes the sweep clears a flag set by an earlier run`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L, more = false)))
        val core = FakeMarkerCore(listOf(report(marked = 1, more = false, accepted = true)))
        val coordinator = coordinator(go, core, initialSweep = true)
        coordinator.run()

        assertFalse(coordinator.sweepPending)
    }

    @Test fun `a rejected confirmation clears the flag even when Go still has more`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L, more = true)), confirmCode = "rejected")
        val core = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        val coordinator = coordinator(go, core, initialSweep = true)
        coordinator.run()

        assertEquals(1, go.confirms.size)
        assertFalse(coordinator.sweepPending)
    }

    @Test fun `an unavailable Go reply keeps sweeping core up to the cap while core reports more`() {
        val go = FakeMarkerGo(listOf("{\"code\":\"unavailable\"}"))
        val core = FakeMarkerCore(listOf(report(marked = 0, more = true, accepted = true)))
        val coordinator = coordinator(go, core, initialSweep = true)
        coordinator.run()

        assertEquals(List(5) { emptyList<NativeRcsReadMarker>() }, core.applied)
        assertEquals(emptyList<String>(), go.confirms)
        assertTrue(coordinator.sweepPending)
    }

    @Test fun `a capped run followed by conn recovered with Go unavailable still sweeps core with an empty apply`() {
        val core = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        val first = coordinator(FakeMarkerGo(listOf(page("a" to 1L, more = true))), core)
        first.run()
        assertTrue(first.sweepPending)
        val appliedBefore = core.applied.size

        val second = coordinator(FakeMarkerGo(listOf("{\"code\":\"unavailable\"}")), core, initialSweep = false, linkEvent = true)
        second.run()

        assertTrue(core.applied.size > appliedBefore)
        assertEquals(emptyList<NativeRcsReadMarker>(), core.applied.last())
    }

    @Test fun `a capped run followed by a link event with an empty Go page still sweeps core with an empty apply`() {
        val core = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        coordinator(FakeMarkerGo(listOf(page("a" to 1L, more = true))), core).run()
        val appliedBefore = core.applied.size

        coordinator(FakeMarkerGo(listOf(page())), core, linkEvent = true).run()

        assertTrue(core.applied.size > appliedBefore)
        assertEquals(emptyList<NativeRcsReadMarker>(), core.applied.last())
    }

    @Test fun `a gateway run with the flag clear makes no Go or core call, even when Go holds a page`() {
        val pageGo = FakeMarkerGo(listOf(page("a" to 1L, more = true)))
        val pageCore = FakeMarkerCore(listOf(report(marked = 1, more = true, accepted = true)))
        coordinator(pageGo, pageCore, linkEvent = false).run()

        assertEquals(0, pageGo.pendingCalls)
        assertEquals(emptyList<String>(), pageGo.confirms)
        assertEquals(emptyList<List<NativeRcsReadMarker>>(), pageCore.applied)

        val emptyGo = FakeMarkerGo(listOf(page()))
        val emptyCore = FakeMarkerCore(listOf(report(accepted = true)))
        coordinator(emptyGo, emptyCore, linkEvent = false).run()

        assertEquals(0, emptyGo.pendingCalls)
        assertEquals(emptyList<List<NativeRcsReadMarker>>(), emptyCore.applied)
    }

    @Test fun `a gateway run with the flag set still reads Go and applies its page`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        coordinator(go, core, initialSweep = true, linkEvent = false).run()

        assertEquals(1, go.pendingCalls)
        assertEquals(listOf(listOf("a" to 1L)), core.applied.map(::pairs))
        assertEquals(1, go.confirms.size)
    }

    @Test fun `a link-event run with the flag clear still reads Go and applies its page`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        coordinator(go, core, linkEvent = true).run()

        assertEquals(1, go.pendingCalls)
        assertEquals(listOf(listOf("a" to 1L)), core.applied.map(::pairs))
        assertEquals(1, go.confirms.size)
    }

    @Test fun `no gateway pass is enqueued when nothing was marked`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 0, accepted = true)))
        val enqueues = AtomicInteger()
        coordinator(go, core, enqueue = { enqueues.incrementAndGet() }).run()

        assertEquals(1, go.confirms.size)
        assertEquals(0, enqueues.get())
    }

    @Test fun `a closed host gate makes no Go or core call and clears a pending sweep`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        val coordinator = coordinator(go, core, permitted = false, initialSweep = true)
        coordinator.run()

        assertEquals(0, go.pendingCalls)
        assertEquals(emptyList<List<NativeRcsReadMarker>>(), core.applied)
        assertFalse(coordinator.sweepPending)
    }

    @Test fun `a torn-down service makes no Go or core call`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        coordinator(go, core, current = { false }).run()

        assertEquals(0, go.pendingCalls)
        assertEquals(emptyList<List<NativeRcsReadMarker>>(), core.applied)
    }

    @Test fun `a lease lost between apply and confirm applies but never confirms`() {
        val go = FakeMarkerGo(listOf(page("a" to 1L)))
        val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
        var checks = 0
        // Checks: the run start, before apply, before confirm. The lease is lost only before the confirm.
        coordinator(go, core, current = { checks += 1; checks < 3 }).run()

        assertEquals(1, core.applied.size)
        assertEquals(emptyList<String>(), go.confirms)
    }

    @Test fun `malformed pages apply nothing and confirm nothing`() {
        val malformed = listOf(
            "not json",
            """{"code":"maybe","generation":1,"more":false,"markers":[]}""",
            """{"code":"ok","generation":1,"markers":[]}""",
            """{"code":"ok","generation":1,"more":"false","markers":[]}""",
            """{"code":"ok","generation":1,"more":false}""",
            """{"code":"ok","generation":1,"more":false,"markers":[{"google_conversation_id":"a"}]}""",
            marker("""{"google_conversation_id":1,"read_through_ms":5}"""),
            marker("""{"google_conversation_id":"","read_through_ms":5}"""),
            marker("""{"google_conversation_id":"a","read_through_ms":"5"}"""),
            marker("""{"google_conversation_id":"a","read_through_ms":5.5}"""),
            marker("""{"google_conversation_id":"a","read_through_ms":true}"""),
            marker("""{"google_conversation_id":"a","read_through_ms":0}"""),
            marker("""{"google_conversation_id":"a","read_through_ms":-3}"""),
            """{"code":"ok","generation":1,"more":false,"markers":[${(1..65).joinToString(",") { """{"google_conversation_id":"c$it","read_through_ms":$it}""" }}]}""",
        )
        for (reply in malformed) {
            val go = FakeMarkerGo(listOf(reply))
            val core = FakeMarkerCore(listOf(report(marked = 1, accepted = true)))
            coordinator(go, core).run()
            // A link event may still take one empty core step; no marker from a malformed page is applied.
            assertTrue(reply, core.applied.all { it.isEmpty() })
            assertEquals(reply, emptyList<String>(), go.confirms)
        }
    }

    @Test fun `a page of exactly sixty-four markers is accepted`() {
        val markers = (1..64).map { "c$it" to it.toLong() }
        val go = FakeMarkerGo(listOf(page(*markers.toTypedArray())))
        val core = FakeMarkerCore(listOf(report(marked = 64, accepted = true)))
        coordinator(go, core).run()

        assertEquals(markers, core.applied.single().map { it.googleConversationId to it.readThroughMs })
    }

    @Test fun `a fifty-one marker slash-heavy page with its generation confirms within the 16 KiB budget and round-trips`() {
        val markers = (0 until 51).map { index ->
            val prefix = if (index == 0) "\"\\" else "//"
            (prefix + "/".repeat(256 - prefix.length - 3) + "%03d".format(index)) to (1_700_000_000_000L + index)
        }
        assertTrue(markers.all { it.first.toByteArray(Charsets.UTF_8).size == 256 })
        val generation = 9_007_199_254_740_993L
        val go = FakeMarkerGo(listOf(page(*markers.toTypedArray(), generation = generation)))
        val core = FakeMarkerCore(listOf(report(marked = 51, accepted = true)))
        coordinator(go, core).run()

        val request = go.confirms.single()
        assertTrue(request.toByteArray(Charsets.UTF_8).size <= 16384)
        assertEquals(generation, JSONObject(request).getLong("owner_generation"))
        assertEquals(markers, confirmedPairs(request))
    }

    private fun coordinator(
        go: FakeMarkerGo,
        core: FakeMarkerCore,
        permitted: Boolean = true,
        current: () -> Boolean = { true },
        enqueue: () -> Unit = {},
        initialSweep: Boolean = false,
        publish: (Boolean) -> Unit = {},
        linkEvent: Boolean = true,
    ) = RcsReadMarkerCoordinator(
        go = go,
        core = core,
        permitted = { permitted },
        current = current,
        enqueueGatewayPass = enqueue,
        initialSweepPending = initialSweep,
        publishSweep = publish,
        triggeredByLinkEvent = linkEvent,
    )

    private fun page(vararg markers: Pair<String, Long>, more: Boolean = false, generation: Long = 1L): String = JSONObject()
        .put("code", "ok")
        .put("generation", generation)
        .put(
            "markers",
            JSONArray().apply {
                markers.forEach { put(JSONObject().put("google_conversation_id", it.first).put("read_through_ms", it.second)) }
            },
        )
        .put("more", more)
        .toString()

    private fun marker(json: String): String = """{"code":"ok","generation":1,"more":false,"markers":[$json]}"""

    private fun report(marked: Int = 0, more: Boolean = false, accepted: Boolean) =
        NativeRcsReadMarkerReport(marked.toUInt(), more, accepted)

    private fun pairs(markers: List<NativeRcsReadMarker>) = markers.map { it.googleConversationId to it.readThroughMs }

    private fun confirmedPairs(json: String): List<Pair<String, Long>> {
        val markers = JSONObject(json).getJSONArray("markers")
        return List(markers.length()) {
            val marker = markers.getJSONObject(it)
            marker.getString("google_conversation_id") to marker.getLong("read_through_ms")
        }
    }
}

private class FakeMarkerGo(
    private val pages: List<String?>,
    private val confirmCode: String = "ok",
) : RcsReadMarkerGo {
    var pendingCalls = 0
    val confirms = mutableListOf<String>()

    override fun pending(): String? {
        val page = pages[minOf(pendingCalls, pages.lastIndex)]
        pendingCalls += 1
        return page
    }

    override fun confirm(requestJson: String): String {
        confirms += requestJson
        return confirmCode
    }
}

private class FakeMarkerCore(private val reports: List<NativeRcsReadMarkerReport>) : RcsReadMarkerCore {
    val applied = mutableListOf<List<NativeRcsReadMarker>>()

    override fun apply(markers: List<NativeRcsReadMarker>): NativeRcsReadMarkerReport {
        applied += markers
        return reports[minOf(applied.size - 1, reports.lastIndex)]
    }
}
