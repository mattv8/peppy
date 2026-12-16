package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeRcsReadMarker
import uniffi.peppy_mobile_bindings.NativeRcsReadMarkerReport

/** Go marker boundary. A null reply means the captured link refused the call before entering the bridge. */
internal interface RcsReadMarkerGo {
    /** The raw `pending` reply. */
    fun pending(): String?

    /** The reply code of a confirmation, or null when the reply could not be read. */
    fun confirm(requestJson: String): String?
}

/** Phone-side marker core operation; the production adapter wraps one generated `NativeClient` for the run. */
internal interface RcsReadMarkerCore {
    fun apply(markers: List<NativeRcsReadMarker>): NativeRcsReadMarkerReport
}

/**
 * Inbound read sync for one run. Each page is applied to core, and exactly the markers core accepted are confirmed. A
 * run stops at [MAX_ITERATIONS] pages. The sweep flag is true only for a run that stopped at that cap with accepted
 * pages and work left; every other stop clears it, and blocked work resumes on the next link event. The flag is
 * published before the gateway pass is enqueued, so that pass's read phase sees it.
 */
internal class RcsReadMarkerCoordinator(
    private val go: RcsReadMarkerGo,
    private val core: RcsReadMarkerCore,
    private val permitted: () -> Boolean,
    private val current: () -> Boolean,
    private val enqueueGatewayPass: () -> Unit,
    initialSweepPending: Boolean = false,
    private val publishSweep: (Boolean) -> Unit = {},
    /** A link event (read/markers, conn/ready, conn/recovered) always gets one core sweep step; a gateway pass does not. */
    private val triggeredByLinkEvent: Boolean = false,
) {
    /** Whether a later trigger still has work to do now. Memory only. */
    @Volatile
    var sweepPending: Boolean = initialSweepPending
        private set

    /** Runs one trigger's sweep. The queue serializes runs, so one call is never concurrent with another. */
    fun run() {
        val state = SweepState()
        try {
            sweep(state)
        } catch (failure: Exception) {
            preserveInterruption(failure)
            recordGoogleMessagesLinkEvent(KIND, "unavailable", 0L)
        } finally {
            finish(state)
        }
    }

    private fun sweep(state: SweepState) {
        if (!current() || !permitted()) return
        // A gateway run sweeps only while the flag is set. A queued gateway run that outlived a clearing run stops here,
        // before Go is read. A link event always runs, so dirty watermarks from an earlier capped run are still swept.
        if (!triggeredByLinkEvent && !sweepPending) return
        var page = readPage()
        state.goMore = page?.more == true
        var iterations = 0
        while (true) {
            val markers = page?.markers.orEmpty()
            if (!current()) return
            val report = core.apply(markers)
            iterations += 1
            state.coreMore = report.more
            if (!report.accepted) return
            state.marked += report.marked.toLong()
            if (page != null && markers.isNotEmpty()) {
                state.taken = true
                if (!current()) return
                // Any reply other than ok leaves the page unconfirmed: the loop stops and nothing is retried here.
                if (go.confirm(confirmRequest(page.generation, markers)) != "ok") return
            }
            if (!(state.goMore || state.coreMore)) return
            if (iterations == MAX_ITERATIONS) {
                state.capped = true
                return
            }
            page = readPage()
            state.goMore = page?.more == true
        }
    }

    private fun readPage(): RcsReadMarkerPage? {
        val reply = go.pending()
        if (reply == null || codeOf(reply) != "ok") {
            recordGoogleMessagesLinkEvent(KIND, "unavailable", 0L)
            return null
        }
        return parseMarkerPage(reply) ?: run {
            recordGoogleMessagesLinkEvent(KIND, "rejected", 0L)
            null
        }
    }

    private fun finish(state: SweepState) {
        val pending = state.capped && (state.goMore || state.coreMore)
        sweepPending = pending
        publishSweep(pending)
        if (state.taken) recordGoogleMessagesLinkEvent(KIND, "markers_taken", 0L)
        if (state.marked > 0L) {
            recordGoogleMessagesLinkEvent(KIND, "markers_applied", 0L)
            try {
                enqueueGatewayPass()
            } catch (failure: Exception) {
                preserveInterruption(failure)
            }
        }
    }

    /** Progress of one run. Only a run that reached the cap can leave the sweep pending. */
    private class SweepState {
        var goMore = false
        var coreMore = false
        var capped = false
        var marked = 0L
        var taken = false
    }

    private companion object {
        const val KIND = "read"
        const val MAX_ITERATIONS = 5
    }
}

/** One parsed `pending` page: at most [MAX_MARKERS] markers and Go's `more` flag. */
private class RcsReadMarkerPage(val markers: List<NativeRcsReadMarker>, val more: Boolean, val generation: Long)

private const val MAX_MARKERS = 64

private fun preserveInterruption(failure: Throwable) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
}

private fun codeOf(reply: String): String = try {
    JSONObject(reply).optString("code")
} catch (_: JSONException) {
    ""
}

/**
 * Strict `pending` page parsing: `code` is `ok`, `generation` is an integral JSON number above zero, `more` is a
 * boolean, and `markers` has at most 64 entries. Each id is a non-empty string, and each `read_through_ms` is an
 * integral JSON number above zero. Any other shape is malformed.
 */
private fun parseMarkerPage(reply: String): RcsReadMarkerPage? {
    val json = try {
        JSONObject(reply)
    } catch (_: JSONException) {
        return null
    }
    if (json.opt("code") != "ok") return null
    val more = json.opt("more") as? Boolean ?: return null
    val generation = when (val raw = json.opt("generation")) {
        is Int -> raw.toLong()
        is Long -> raw
        else -> return null
    }
    if (generation <= 0L) return null
    val array = json.opt("markers") as? JSONArray ?: return null
    if (array.length() > MAX_MARKERS) return null
    val markers = ArrayList<NativeRcsReadMarker>(array.length())
    for (index in 0 until array.length()) {
        markers += parseMarker(array.opt(index)) ?: return null
    }
    return RcsReadMarkerPage(markers, more, generation)
}

private fun parseMarker(value: Any?): NativeRcsReadMarker? {
    val marker = value as? JSONObject ?: return null
    val id = marker.opt("google_conversation_id") as? String ?: return null
    if (id.isEmpty()) return null
    val readThrough = when (val raw = marker.opt("read_through_ms")) {
        is Int -> raw.toLong()
        is Long -> raw
        else -> return null
    }
    if (readThrough <= 0L) return null
    return NativeRcsReadMarker(id, readThrough)
}

/**
 * The confirmation body `{"owner_generation":N,"markers":[{"google_conversation_id":…,"read_through_ms":M},…]}`. Strings
 * escape only `"`, `\`, and control characters below 0x20, so the body is never longer than Go's encoding of the same
 * markers.
 */
internal fun confirmRequest(generation: Long, markers: List<NativeRcsReadMarker>): String = buildString {
    append("{\"owner_generation\":").append(generation).append(",\"markers\":[")
    markers.forEachIndexed { index, marker ->
        if (index > 0) append(',')
        append("{\"google_conversation_id\":\"")
        appendEscaped(marker.googleConversationId)
        append("\",\"read_through_ms\":").append(marker.readThroughMs).append('}')
    }
    append("]}")
}

private fun StringBuilder.appendEscaped(value: String) {
    for (ch in value) {
        when {
            ch == '"' -> append("\\\"")
            ch == '\\' -> append("\\\\")
            ch < ' ' -> append("\\u%04x".format(ch.code))
            else -> append(ch)
        }
    }
}

/** Production Go port over the captured lease; a null lease means no link answered. */
internal class RcsReadMarkerGoAdapter(private val lease: LinkHandleLease?) : RcsReadMarkerGo {
    override fun pending(): String? = lease?.let { held ->
        LinkRuntime.withCapturedLinkOperation(held) { it.pendingConversationReadMarkers() }
    }

    override fun confirm(requestJson: String): String? {
        val reply = lease?.let { held ->
            LinkRuntime.withCapturedLinkOperation(held) { it.confirmConversationReadMarkers(requestJson) }
        } ?: return null
        return try {
            JSONObject(reply).optString("code")
        } catch (_: JSONException) {
            null
        }
    }
}

/** Production core port over the generated client of the run. A missing client means nothing can be applied. */
internal class RcsReadMarkerCoreAdapter(private val client: NativeClient?) : RcsReadMarkerCore {
    override fun apply(markers: List<NativeRcsReadMarker>): NativeRcsReadMarkerReport {
        val native = client ?: throw IllegalStateException("read_marker_client_unavailable")
        return native.applyRcsReadMarkers(markers)
    }
}
