package dev.peppy.mobile.googlemessages

import android.content.Context
import android.os.SystemClock
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkCount
import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import dev.peppy.mobile.gateway.NativeGateway
import org.json.JSONArray
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeRcsIngestOutcome
import uniffi.peppy_mobile_bindings.NativeRcsReactionEntry
import uniffi.peppy_mobile_bindings.NativeRcsObservationProvenance
import uniffi.peppy_mobile_bindings.NativeRcsReceiveContext
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/** Result of one per-conversation recovery run. */
internal enum class RcsRecoveryResult {
    /** The watermark reached the run's target and the gap is closed. */
    COMPLETE,

    /** Progress is kept (cap hit) or a failed page cleared the hint. A later trigger retries. */
    INCOMPLETE,

    /** An ingest, signal or core write failed, or the run was cancelled. The last durable write stands. */
    ABORTED,
}

internal class RcsReceiveCoordinator(
    context: Context,
    private val core: RcsReceiveCore = GeneratedRcsReceiveCore(context.applicationContext),
    private val enabled: () -> Boolean = GoogleMessagesLinkService::nativeRcsEnabled,
    private val bootstrapRequest: (String) -> Unit = DEFAULT_BOOTSTRAP_REQUEST,
    /** One fresh complete snapshot ingest for group records; false when no complete snapshot was available. */
    private val reconcileGroups: () -> Boolean = GoogleMessagesLinkService::requestRcsGroupReconcile,
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val elapsedMs: () -> Long = SystemClock::elapsedRealtime,
    /** Wakes a gateway pass after core invalidates a mapping for a protocol switch. Best effort. */
    private val requestUpload: () -> Unit = { GatewayWork.enqueueAfterCapture(context.applicationContext, GatewayEnqueueCause.RCS_RECEIVE) },
    private val requestReactionUpload: () -> Unit = { GatewayWork.enqueueAfterCapture(context.applicationContext, GatewayEnqueueCause.RCS_REACTION_RECEIVE) },
    private val requestMediaReceive: () -> Unit = GoogleMessagesLinkService::requestRcsMediaReceive,
    /** Hands an unmapped live record to targeted bootstrap, falling back to the ordinary request. */
    private val bootstrapLiveRecord: (String, Long?, String) -> Unit = { googleId, _, _ -> bootstrapRequest(googleId) },
) : RcsReceiveSink {
    private val locks = ConcurrentHashMap<String, Any>()
    private val sweepLock = Any()
    private var sweepContinuation: String? = null
    private val swept = mutableMapOf<String, Swept>()
    private var memoGeneration = 0L

    override fun receive(recordJson: String) {
        if (!enabled()) return
        val event = parseLiveEvent(recordJson) ?: return
        val googleId = event.googleConversationId
        if (event is LiveEvent.Dropped) {
            bootstrapRequest(googleId)
            return
        }
        var context = runCatching { core.context(googleId) }.getOrNull()
        if (context == null && event is LiveEvent.Record && reconcileGroups()) {
            // An unmapped group record: the fresh snapshot may have linked or created its group. Retry once.
            context = runCatching { core.context(googleId) }.getOrNull()
        }
        if (context == null) {
            if (event is LiveEvent.Record) {
                val sentAtMs = runCatching { JSONObject(event.record).optLong("sent_at_ms").takeIf { it > 0L } }.getOrNull()
                bootstrapLiveRecord(googleId, sentAtMs, event.record)
            }
            return
        }
        ingestMappedEvent(context, event)
    }

    internal fun ingestOwnedLiveRecordJson(recordJson: String): Boolean {
        if (!enabled()) return false
        // Pending triggers store the record itself, while live callbacks contain an envelope.
        val envelope = runCatching {
            JSONObject().put("code", "ok").put("record", JSONObject(recordJson)).toString()
        }.getOrNull() ?: return false
        val event = (parseLiveEvent(recordJson) ?: parseLiveEvent(envelope)) as? LiveEvent.Record ?: return false
        val context = runCatching { core.context(event.googleConversationId) }.getOrNull() ?: return false
        return ingestMappedEvent(context, event, requestBootstrapOnUnproven = false)
    }

    private fun ingestMappedEvent(context: NativeRcsReceiveContext, event: LiveEvent, requestBootstrapOnUnproven: Boolean = true): Boolean {
        val googleId = event.googleConversationId
        // Unknown group senders get one snapshot re-read per record before the record is ingested unattributed.
        if (event is LiveEvent.Record && unknownGroupSender(event.record)) reconcileGroups()
        var invalidated = false
        var outboxEnqueued = false
        var reactionsIngested = false
        var mediaReceiveNeeded = false
        var consumed = false
        synchronized(lock(context.conversationId)) {
            if (!enabled()) return false
            when (event) {
                is LiveEvent.Record -> runCatching {
                    val outcome = core.ingest(context, event.record, NativeRcsObservationProvenance.LIVE)
                    consumed = outcome.recordOutcome != UNPROVEN_REFUSAL &&
                        outcome.recordOutcome != OWNERSHIP_STALE_REFUSAL && outcome.recordOutcome != GATEWAY_UNAVAILABLE_REFUSAL
                    if (outcome.outboxEnqueued) outboxEnqueued = true
                    if (ingestReactions(event.record)) reactionsIngested = true
                    // Wake receive downloads even on Duplicate so late attachments or upgraded media refs download immediately.
                    if (event.hasAttachments && !outcome.recordOutcome.startsWith(REJECTED_PREFIX)) {
                        mediaReceiveNeeded = true
                    }
                    // The proof was withdrawn after the context was read. A new proof reopens the
                    // lane, and recovery then fetches this record from the unchanged watermark.
                    if (requestBootstrapOnUnproven && outcome.recordOutcome == UNPROVEN_REFUSAL) bootstrapRequest(googleId)
                }
                is LiveEvent.ProtocolSwitch -> {
                    invalidated = invalidateWithFreshContext(context, googleId, event.sentAtMs, live = !event.historical).second.getOrNull() == true
                    if (invalidated) {
                        recordGoogleMessagesLinkEvent("recovery", "live_switch_invalidated", 0)
                    }
                }
                is LiveEvent.Dropped -> Unit
            }
        }
        if (invalidated || outboxEnqueued) requestGatewayUpload()
        if (reactionsIngested) requestReactionGatewayUpload()
        if (mediaReceiveNeeded) requestMediaReceiveBestEffort()
        return consumed
    }

    private fun requestGatewayUpload() {
        runCatching { requestUpload() }
    }

    private fun requestReactionGatewayUpload() {
        runCatching { requestReactionUpload() }
    }

    private fun requestMediaReceiveBestEffort() {
        try {
            requestMediaReceive()
        } catch (_: Throwable) {
            recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0)
        }
    }

    /**
     * Ingests the record's reaction set, including for records core reports as duplicates. Returns true only when core
     * enqueued a new or changed set. A failure never aborts the record.
     */
    private fun ingestReactions(record: String): Boolean {
        val facts = reactionFactsOf(record) ?: return false
        return runCatching {
            core.ingestReactions(facts.googleConversationId, facts.googleMessageId, facts.reactions, nowMs())
        }.onFailure { recordGoogleMessagesLinkEvent("reaction", "ingest_failed", 0) }
            .getOrDefault(false)
    }

    private fun unknownGroupSender(record: String): Boolean =
        runCatching { JSONObject(record).optBoolean("sender_unknown") }.getOrDefault(false)

    /**
     * Restart and ready sweep. Skips conversations whose index shows no activity since their watermark, and
     * recovers at most [SWEEP_CAP] others. The next sweep continues after the last recovered conversation and wraps.
     */
    fun resume(
        handle: LinkHandle,
        cancelled: AtomicBoolean = AtomicBoolean(),
        current: () -> Boolean = { true },
    ) {
        val startedAt = elapsedMs()
        if (!enabled() || !current()) return
        val contexts = runCatching { core.contexts() }.getOrDefault(emptyList())
        if (contexts.isEmpty()) return
        // Captured once: a sweep that is not recording creates no tally and reads no refusal fields.
        val tally = if (SyncDiagnostics.enabled) SweepTally() else null
        val activity = lastActivity(handle, contexts, tally)
        if (tally != null && tally.activityComplete) {
            val owned = contexts.map { it.googleConversationId }.distinct()
            val indexed = owned.count { activity.containsKey(it) }
            recordGoogleMessagesLinkCount("sweep", "owned_indexed", indexed.toLong())
            recordGoogleMessagesLinkCount("sweep", "owned_unindexed", (owned.size - indexed).toLong())
        }
        val generation = synchronized(sweepLock) { memoGeneration }
        val ordered = orderForSweep(contexts, activity)
        val start = sweepStart(ordered)
        var recovered = 0
        var considered = 0
        var skipped = 0
        var skippedIdle = 0
        var complete = 0
        var incomplete = 0
        var aborted = 0
        var pages = 0
        var last: String? = null
        for (context in ordered.drop(start) + ordered.take(start)) {
            if (recovered == SWEEP_CAP || !active(cancelled, current)) break
            considered += 1
            val activityMs = activity[context.googleConversationId]
            if (isIdle(context, activityMs) || unchanged(context, activityMs)) {
                skipped += 1
                if (isIdle(context, activityMs)) skippedIdle += 1
                continue
            }
            val hinted = context.resumeHint != null
            val recovery = recover(handle, context, cancelled, current, tally)
            pages += recovery.pages
            when (recovery.result) {
                RcsRecoveryResult.COMPLETE -> {
                    complete += 1
                    // A walk resumed from a hint covers only the older tail, so it cannot vouch for the newest activity.
                    if (!hinted) storeSweep(context.googleConversationId, activityMs, generation)
                }
                RcsRecoveryResult.INCOMPLETE -> incomplete += 1
                RcsRecoveryResult.ABORTED -> aborted += 1
            }
            recovered += 1
            last = context.googleConversationId
        }
        synchronized(sweepLock) { sweepContinuation = last }
        if (skippedIdle > 0) recordGoogleMessagesLinkEvent("link", "rcs_sweep_skipped_idle", 0)
        tally?.report()
        BackgroundDiagnostics.rcsSweep(considered, skipped, complete, incomplete, aborted, pages, elapsedMs() - startedAt, tally?.rpcEntered ?: 0)
    }

    fun invalidateSweepMemo() = synchronized(sweepLock) {
        swept.clear()
        memoGeneration += 1
    }

    /** Targeted recovery for one owned conversation, used after a claim and for owned targets. */
    fun resumeConversation(
        handle: LinkHandle,
        googleConversationId: String,
        cancelled: AtomicBoolean = AtomicBoolean(),
        current: () -> Boolean = { true },
    ): RcsRecoveryResult {
        synchronized(sweepLock) { swept.remove(googleConversationId) }
        val context = runCatching { core.context(googleConversationId) }.getOrNull()
            ?: return aborted("context_missing")
        return recover(handle, context, cancelled, current).result
    }

    private data class Recovery(val result: RcsRecoveryResult, val pages: Int)

    private fun recover(
        handle: LinkHandle,
        initial: NativeRcsReceiveContext,
        cancelled: AtomicBoolean,
        current: () -> Boolean,
        tally: SweepTally? = null,
    ): Recovery {
        val invalidated = AtomicBoolean()
        val outboxEnqueued = AtomicBoolean()
        val reactionsIngested = AtomicBoolean()
        val mediaReceiveNeeded = AtomicBoolean()
        val pages = AtomicInteger()
        val result = synchronized(lock(initial.conversationId)) {
            traverse(handle, initial, cancelled, current, invalidated, outboxEnqueued, reactionsIngested, mediaReceiveNeeded, pages, tally)
        }
        when (result) {
            RcsRecoveryResult.ABORTED -> recordGoogleMessagesLinkEvent("link", "rcs_recovery_aborted", 0)
            RcsRecoveryResult.INCOMPLETE -> recordGoogleMessagesLinkEvent("link", "rcs_recovery_incomplete", 0)
            RcsRecoveryResult.COMPLETE -> Unit
        }
        if (invalidated.get() || outboxEnqueued.get()) requestGatewayUpload()
        if (reactionsIngested.get()) requestReactionGatewayUpload()
        if (mediaReceiveNeeded.get()) requestMediaReceiveBestEffort()
        return Recovery(result, pages.get())
    }

    /**
     * Walks backward from the hint cursor, or from the newest page. Records in the slack window are ingested.
     * Records older than `watermark - SLACK` are never ingested. A page with only such records, or the last page,
     * completes the run. Progress is written after each page's ingests and before the next fetch.
     */
    private fun traverse(
        handle: LinkHandle,
        initial: NativeRcsReceiveContext,
        cancelled: AtomicBoolean,
        current: () -> Boolean,
        invalidated: AtomicBoolean,
        outboxEnqueued: AtomicBoolean,
        reactionsIngested: AtomicBoolean,
        mediaReceiveNeeded: AtomicBoolean,
        pages: AtomicInteger,
        tally: SweepTally?,
    ): RcsRecoveryResult {
        var context = initial
        val floorMs = initial.watermarkMs - SLACK_MS
        val hint = initial.resumeHint?.takeIf { it.targetMs >= initial.watermarkMs }
        var cursor: String? = hint?.cursor
        var targetMs: Long? = hint?.targetMs
        val usedCursors = HashSet<String>()
        // One snapshot re-read per conversation traversal, before its first unattributed group record.
        var rereadDone = false
        repeat(MAX_PAGES) {
            if (!active(cancelled, current)) return aborted("cancelled")
            val requested = cursor.orEmpty()
            usedCursors += requested
            pages.incrementAndGet()
            val page = fetchPage(handle, context.googleConversationId, requested, tally) ?: return incomplete(context, "page_failed")
            val pageTarget = targetMs ?: page.records.maxOfOrNull { it.sentAtMs }
            targetMs = pageTarget
            for (record in page.records) {
                if (!active(cancelled, current)) return aborted("cancelled")
                if (record.sentAtMs >= floorMs && !rereadDone && unknownGroupSender(record.json)) {
                    reconcileGroups()
                    rereadDone = true
                }
                if (record.sentAtMs >= floorMs && ingestAborts(context, record, outboxEnqueued, reactionsIngested, mediaReceiveNeeded)) return aborted("ingest_refused")
            }
            for (signal in page.signals) {
                if (!active(cancelled, current)) return aborted("cancelled")
                val (updatedContext, result) = invalidateWithFreshContext(context, signal.googleConversationId, signal.sentAtMs, live = false)
                context = updatedContext
                val signalInvalidated = result.getOrElse { return aborted("signal_failed") }
                if (signalInvalidated) {
                    invalidated.set(true)
                    recordGoogleMessagesLinkEvent("recovery_signal_age", signalAge(signal.sentAtMs), 0)
                    return aborted("signal_invalidated")
                }
                recordGoogleMessagesLinkEvent("recovery_skipped_age", signalAge(signal.sentAtMs), 0)
                recordGoogleMessagesLinkEvent("recovery", "stale_signal_skipped", 0)
            }
            if (!page.hasMore || (page.records.isNotEmpty() && page.records.all { it.sentAtMs < floorMs }) ||
                page.newestMs in 1 until floorMs) {
                return finish(context, pageTarget)
            }
            val next = page.nextCursor
            if (next == null || next in usedCursors) return incomplete(context, "cursor_invalid")
            if (pageTarget != null) {
                if (!write { core.recordProgress(context, pageTarget, next) }) return aborted("progress_failed")
                context = runCatching { core.context(context.googleConversationId) }.getOrNull()
                    ?: return aborted("context_reload_missing")
            }
            cursor = next
        }
        recordGoogleMessagesLinkEvent("recovery_incomplete", "page_cap", 0)
        return RcsRecoveryResult.INCOMPLETE
    }

    private fun invalidateWithFreshContext(
        currentContext: NativeRcsReceiveContext,
        signalGoogleId: String,
        sentAtMs: Long?,
        live: Boolean = false,
    ): Pair<NativeRcsReceiveContext, Result<Boolean>> {
        fun invalidate(context: NativeRcsReceiveContext) =
            if (live) core.invalidateLive(context, signalGoogleId, sentAtMs) else core.invalidate(context, signalGoogleId, sentAtMs)
        val first = runCatching { invalidate(currentContext) }
        if (first.isSuccess) return currentContext to first
        val refreshed = runCatching { core.context(currentContext.googleConversationId) }.getOrNull()
        if (refreshed != null && refreshed.conversationId == currentContext.conversationId &&
            refreshed.ownershipGeneration == currentContext.ownershipGeneration &&
            refreshed.expectation.linkGeneration == currentContext.expectation.linkGeneration &&
            refreshed.expectation.sessionGeneration == currentContext.expectation.sessionGeneration &&
            refreshed.expectation.contextRevision > currentContext.expectation.contextRevision) {
            return refreshed to runCatching { invalidate(refreshed) }
        }
        return currentContext to first
    }

    /** Closes the gap at [targetMs]. An empty first page writes nothing unless a stale gap or hint must be cleared. */
    private fun finish(context: NativeRcsReceiveContext, targetMs: Long?): RcsRecoveryResult {
        if (targetMs == null && !context.incomplete && context.resumeHint == null) return RcsRecoveryResult.COMPLETE
        return if (write { core.complete(context, targetMs ?: context.watermarkMs) }) RcsRecoveryResult.COMPLETE else aborted("finish_failed")
    }

    /** A fetch, cursor or sanity failure: keep the watermark, drop the hint, and leave the gap open. */
    private fun failedPage(context: NativeRcsReceiveContext): RcsRecoveryResult =
        if (write { core.clearHint(context) }) RcsRecoveryResult.INCOMPLETE else aborted("clear_hint_failed")

    private fun incomplete(context: NativeRcsReceiveContext, reason: String): RcsRecoveryResult =
        failedPage(context).also { if (it == RcsRecoveryResult.INCOMPLETE) recordGoogleMessagesLinkEvent("recovery_incomplete", reason, 0) }

    private fun aborted(code: String): RcsRecoveryResult {
        recordGoogleMessagesLinkEvent("recovery_abort", code, 0)
        return RcsRecoveryResult.ABORTED
    }

    private fun signalAge(sentAtMs: Long?): String {
        if (sentAtMs == null) return "absent"
        val ageMs = nowMs() - sentAtMs
        return when {
            ageMs < 0 -> "future"
            ageMs < TWO_MINUTES_MS -> "under_2m"
            ageMs < 15 * 60 * 1000L -> "under_15m"
            ageMs < 60 * 60 * 1000L -> "under_1h"
            ageMs < 24 * 60 * 60 * 1000L -> "under_24h"
            else -> "older"
        }
    }

    private fun fetchPage(handle: LinkHandle, googleId: String, cursor: String, tally: SweepTally?): Page? {
        val response = runCatching { handle.fetchRcsGap(googleId, cursor) }.getOrNull()
        val page = response?.let { parsePage(it, tally != null) }
        if (page == null) {
            tally?.bridgeFailed()
            return null
        }
        tally?.add(page)
        return page.takeIf { it.code == "ok" }
    }

    /** True when the ingest must abort the run. A duplicate or a provider-floor refusal is a skip. */
    private fun ingestAborts(
        context: NativeRcsReceiveContext,
        record: PageRecord,
        outboxEnqueued: AtomicBoolean,
        reactionsIngested: AtomicBoolean,
        mediaReceiveNeeded: AtomicBoolean,
    ): Boolean {
        val outcome = runCatching {
            core.ingest(context, record.json, NativeRcsObservationProvenance.HISTORICAL).also {
                if (ingestReactions(record.json)) reactionsIngested.set(true)
            }
        }.getOrNull() ?: return true
        if (outcome.outboxEnqueued) outboxEnqueued.set(true)
        if (record.hasAttachments && !outcome.recordOutcome.startsWith(REJECTED_PREFIX)) {
            mediaReceiveNeeded.set(true)
        }
        val refusal = listOfNotNull(outcome.recordOutcome, outcome.statusOutcome).firstOrNull { it.startsWith(REJECTED_PREFIX) } ?: return false
        return refusal != PROVIDER_FLOOR_REFUSAL
    }

    private fun write(block: () -> String): Boolean = runCatching(block).getOrNull() == RECORDED

    private fun active(cancelled: AtomicBoolean, current: () -> Boolean) = !cancelled.get() && enabled() && current()

    private fun lastActivity(handle: LinkHandle, contexts: List<NativeRcsReceiveContext>, tally: SweepTally?): Map<String, Long> {
        val activity = HashMap<String, Long>()
        contexts.map { it.googleConversationId }.distinct().chunked(MAX_ACTIVITY_IDS).forEach { ids ->
            val map = runCatching { JSONObject(handle.conversationLastActivity(JSONArray(ids).toString())) }.getOrNull()
                ?.takeIf { it.optString("code") == "ok" && it.optBoolean("complete") }
                ?.optJSONObject("last_message_ms")
            if (map == null) {
                if (tally != null) tally.activityComplete = false
                return@forEach
            }
            for (id in ids) if (map.has(id)) activity[id] = map.optLong(id)
        }
        return activity
    }

    /** Unknown or zero activity first, then most recent first. */
    private fun orderForSweep(contexts: List<NativeRcsReceiveContext>, activity: Map<String, Long>): List<NativeRcsReceiveContext> {
        val (known, unknown) = contexts.partition { (activity[it.googleConversationId] ?: 0L) > 0L }
        return unknown + known.sortedByDescending { activity.getValue(it.googleConversationId) }
    }

    private fun sweepStart(ordered: List<NativeRcsReceiveContext>): Int {
        val id = synchronized(sweepLock) { sweepContinuation } ?: return 0
        return ordered.indexOfFirst { it.googleConversationId == id } + 1
    }

    /** Only a known, positive activity time below the slack-adjusted watermark, with no open gap, is idle. */
    private fun isIdle(context: NativeRcsReceiveContext, lastMessageMs: Long?): Boolean =
        lastMessageMs != null && lastMessageMs > 0 && lastMessageMs < context.watermarkMs - SLACK_MS &&
            context.resumeHint == null && !context.incomplete

    private fun unchanged(context: NativeRcsReceiveContext, activityMs: Long?): Boolean = synchronized(sweepLock) {
        val entry = swept[context.googleConversationId] ?: return@synchronized false
        activityMs != null && activityMs > 0 && entry.activityMs == activityMs &&
            elapsedMs() - entry.atElapsedMs < SWEEP_MEMO_MAX_AGE_MS &&
            context.resumeHint == null && !context.incomplete
    }

    private fun storeSweep(googleConversationId: String, activityMs: Long?, generation: Long) {
        if (activityMs == null || activityMs <= 0) return
        synchronized(sweepLock) {
            if (memoGeneration == generation) swept[googleConversationId] = Swept(activityMs, elapsedMs())
        }
    }

    private fun lock(conversationId: String) = locks.getOrPut(conversationId) { Any() }

    private fun parseLiveEvent(json: String): LiveEvent? = runCatching {
        val envelope = JSONObject(json)
        when (envelope.getString("code")) {
            "ok" -> envelope.getJSONObject("record").let { record ->
                val hasAttachments = record.optJSONArray("attachments")?.let { it.length() > 0 } == true
                LiveEvent.Record(record.getString("google_conversation_id"), record.toString(), hasAttachments)
            }
            "protocol_switch" -> LiveEvent.ProtocolSwitch(envelope.getString("google_conversation_id"), envelope.optLong("sent_at_ms").takeIf { it > 0 }, envelope.optBoolean("historical", false))
            "conversation_unsupported" -> envelope.optString("google_conversation_id").takeIf { it.isNotBlank() }?.let { LiveEvent.Dropped(it) }
            else -> null
        }
    }.getOrNull()

    private fun parsePage(json: String, diagnostics: Boolean): Page? = runCatching {
        val value = JSONObject(json)
        val records = value.optJSONArray("records") ?: JSONArray()
        val signals = value.optJSONArray("signals") ?: JSONArray()
        Page(
            code = value.getString("code"),
            records = List(records.length()) { index ->
                records.getJSONObject(index).let { record ->
                    val hasAttachments = record.optJSONArray("attachments")?.let { it.length() > 0 } == true
                    PageRecord(record.toString(), record.optLong("sent_at_ms"), hasAttachments)
                }
            },
            signals = List(signals.length()) { index ->
                signals.getJSONObject(index).let { signal ->
                    PageSignal(signal.getString("google_conversation_id"), signal.optLong("sent_at_ms").takeIf { it > 0 })
                }
            },
            nextCursor = value.optString("next_cursor").takeIf(String::isNotEmpty),
            hasMore = value.optBoolean("has_more"),
            newestMs = value.optLong("newest_ms"),
            refusal = if (diagnostics) value.optString("refusal") else "",
            rpcEntered = diagnostics && value.optBoolean("rpc_entered"),
        )
    }.getOrNull()

    private data class Page(
        val code: String,
        val records: List<PageRecord>,
        val signals: List<PageSignal>,
        val nextCursor: String?,
        val hasMore: Boolean,
        val newestMs: Long,
        /** Go's refusal word on a non-ok page; empty when absent. */
        val refusal: String,
        val rpcEntered: Boolean,
    )

    /** Per-sweep counts of gap-page outcomes, reported once when the sweep ends. Targeted recoveries do not tally. */
    private class SweepTally {
        var activityComplete = true
        var rpcEntered = 0
            private set
        private val refusals = IntArray(SWEEP_REFUSALS.size)

        fun add(page: Page) {
            if (page.code == "ok") {
                rpcEntered += 1
                return
            }
            if (page.rpcEntered) rpcEntered += 1
            refusals[GO_SWEEP_REFUSALS.indexOf(page.refusal).takeIf { it >= 0 } ?: OTHER_REFUSAL] += 1
        }

        fun bridgeFailed() {
            refusals[BRIDGE_FAILED_REFUSAL] += 1
        }

        fun report() {
            SWEEP_REFUSALS.forEachIndexed { index, word ->
                if (refusals[index] != 0) recordGoogleMessagesLinkCount("sweep_refusal", word, refusals[index].toLong())
            }
        }
    }

    private data class Swept(val activityMs: Long, val atElapsedMs: Long)

    private class PageRecord(val json: String, val sentAtMs: Long, val hasAttachments: Boolean)
    private class PageSignal(val googleConversationId: String, val sentAtMs: Long?)

    private sealed interface LiveEvent {
        val googleConversationId: String
        data class Record(override val googleConversationId: String, val record: String, val hasAttachments: Boolean) : LiveEvent
        data class ProtocolSwitch(override val googleConversationId: String, val sentAtMs: Long?, val historical: Boolean = false) : LiveEvent
        data class Dropped(override val googleConversationId: String) : LiveEvent
    }

    private companion object {
        val DEFAULT_BOOTSTRAP_REQUEST: (String) -> Unit = { GoogleMessagesLinkService.requestTargetedRcsBootstrap(it) }
        const val SLACK_MS = 15 * 60 * 1000L
        const val TWO_MINUTES_MS = 2 * 60 * 1000L
        const val HOUR_MS = 60 * 60 * 1000L
        const val SWEEP_MEMO_MAX_AGE_MS = 2 * HOUR_MS
        const val MAX_PAGES = 32
        const val SWEEP_CAP = 25
        const val MAX_ACTIVITY_IDS = 500
        const val RECORDED = "recorded"
        const val REJECTED_PREFIX = "rejected:"
        const val PROVIDER_FLOOR_REFUSAL = "rejected:provider_floor"
        const val UNPROVEN_REFUSAL = "rejected:conversation_unproven"
        const val OWNERSHIP_STALE_REFUSAL = "rejected:ownership_stale"
        const val GATEWAY_UNAVAILABLE_REFUSAL = "rejected:gateway_unavailable"

        /** Refusal words Go puts in a non-ok gap page. Diagnostic codes 392-400 follow this order. */
        val GO_SWEEP_REFUSALS = listOf(
            "runtime_unavailable", "rpc_busy", "verification_unavailable", "index_incomplete", "pending_events",
            "conversation_missing", "conversation_unsupported_type", "token_invalid", "rpc_failed",
        )
        /** Every sweep refusal word, in diagnostic code order: 392-400 from Go, then 401 bridge_failed and 402 other. */
        val SWEEP_REFUSALS = GO_SWEEP_REFUSALS + listOf("bridge_failed", "other")
        val BRIDGE_FAILED_REFUSAL = GO_SWEEP_REFUSALS.size
        val OTHER_REFUSAL = GO_SWEEP_REFUSALS.size + 1
    }
}

internal interface RcsReceiveCore {
    fun context(googleId: String): NativeRcsReceiveContext?
    fun contexts(): List<NativeRcsReceiveContext>
    fun ingest(context: NativeRcsReceiveContext, record: String, provenance: NativeRcsObservationProvenance): NativeRcsIngestOutcome

    /** Fenced hint write, called strictly after the page's ingests. Returns `recorded` or `rejected:<code>`. */
    fun recordProgress(context: NativeRcsReceiveContext, targetMs: Long, cursor: String): String

    /** Fenced watermark advance to the maximum of the stored and [targetMs] values. Clears hint and gap. */
    fun complete(context: NativeRcsReceiveContext, targetMs: Long): String

    /** Fenced hint removal that keeps the gap open for a later trigger. */
    fun clearHint(context: NativeRcsReceiveContext): String
    fun invalidate(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?): Boolean
    fun invalidateLive(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?): Boolean

    /** Publishes the record's full reaction set; true only when core published a changed set. */
    fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long): Boolean
}

private class GeneratedRcsReceiveCore(private val context: Context) : RcsReceiveCore {
    private fun client() = checkNotNull(NativeGateway.open(context))
    override fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long) =
        client().ingestRcsMessageReactions(googleConversationId, googleMessageId, reactions, observedAtMs)
    override fun context(googleId: String) = client().gatewayRcsReceiveContext(googleId)
    override fun contexts() = client().gatewayRcsLinkOwnedConversations()
    override fun ingest(context: NativeRcsReceiveContext, record: String, provenance: NativeRcsObservationProvenance) = if (provenance == NativeRcsObservationProvenance.LIVE) client().gatewayIngestGoRcsRecordJson(context.conversationId, context.ownershipGeneration, record) else client().gatewayIngestRcsProjectedObservation(context.conversationId, context.ownershipGeneration, record, provenance)
    override fun recordProgress(context: NativeRcsReceiveContext, targetMs: Long, cursor: String) = client().gatewayRecordRcsRecoveryProgress(context.conversationId, context.ownershipGeneration, targetMs, cursor)
    override fun complete(context: NativeRcsReceiveContext, targetMs: Long) = client().gatewayCompleteRcsRecovery(context.conversationId, context.ownershipGeneration, targetMs)
    override fun clearHint(context: NativeRcsReceiveContext) = client().gatewayClearRcsRecoveryHint(context.conversationId, context.ownershipGeneration)
    override fun invalidate(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?) =
        client().gatewayInvalidateRcsContextForGoogleEvent(context.conversationId, googleId, context.expectation, eventAtMs) != null
    override fun invalidateLive(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?) =
        client().gatewayInvalidateRcsContextForLiveGoogleEvent(context.conversationId, googleId, context.expectation, eventAtMs) != null
}
