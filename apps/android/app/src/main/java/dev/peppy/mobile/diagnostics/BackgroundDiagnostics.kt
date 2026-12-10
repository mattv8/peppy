package dev.peppy.mobile.diagnostics

import dev.peppy.mobile.RemoteMessagingStatus
import dev.peppy.mobile.contacts.ContactPassReport
import uniffi.peppy_mobile_bindings.NativePermitState

internal object CarrierWaitReason {
    const val PERMISSION_MISSING = 1; const val ROUTE_UNRESOLVED = 2; const val MMS_DISABLED = 3
    const val EARLIER_IN_THREAD = 4; const val PDU_UNAVAILABLE = 5; const val BODY_UNREADABLE = 6
    const val PREPARATION_FAILED = 7; const val ROUTE_CHANGED = 8; const val EFFECT_NOT_PERMITTED = 9
    const val PERMIT_INVALID = 10
    const val PROOF_BLOCKED = 22
    /** A phone rule holds or refuses this command. Waiting, never refused, and never proof-blocked. */
    const val RULE_HELD = 29
    const val SIZE = 31
    fun permit(state: NativePermitState): Int = when (state) {
        NativePermitState.PERMIT -> PERMIT_INVALID
        NativePermitState.ALREADY_ATTEMPTED -> 11
        NativePermitState.NOT_RECEIVED -> 12
        NativePermitState.STALE_EPOCH -> 13
        NativePermitState.EPOCH_NOT_ACTIVE -> 14
        NativePermitState.MEDIA_UNAVAILABLE -> 15
        NativePermitState.HISTORICAL -> 16
        NativePermitState.CANCELLATION_REQUESTED -> 17
        NativePermitState.RESTORE_GUARDED -> 18
        NativePermitState.ROUTE_UNAVAILABLE -> 19
        NativePermitState.UNKNOWN_ROUTE -> 20
        NativePermitState.MAPPING_UNPROVEN -> 21
        NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE -> PROOF_BLOCKED
        NativePermitState.GROUP_MEMBERS_CHANGED -> 23
        NativePermitState.GROUP_UPDATE_REQUIRED -> 24
        NativePermitState.GROUP_WITHDRAWN -> 25
        NativePermitState.GROUP_CREATE_UNCONFIRMED -> 26
        NativePermitState.GROUP_CREATE_NOT_RCS -> 27
        NativePermitState.GROUP_CREATE_PENDING -> 28
        NativePermitState.RULE_HELD -> RULE_HELD
    }
}

/** Numeric, phase-level summaries for background work. */
internal object BackgroundDiagnostics {
    const val MMS_CLEANUP_PHASE = 20L
    const val PHONE_RULES_PHASE = 27L

    fun carrierDispatch(transport: Int, submitted: Int, refused: Int, waiting: Int, reasons: IntArray) {
        if (!SyncDiagnostics.enabled) return
        SyncDiagnostics.record(SyncTraceEvent.CARRIER_DISPATCH, SyncTraceField.TRANSPORT to transport.toLong(), SyncTraceField.SUBMITTED to submitted.toLong(), SyncTraceField.REFUSED to refused.toLong(), SyncTraceField.WAITING to waiting.toLong())
        reasons.forEachIndexed { reason, count ->
            if (count > 0) SyncDiagnostics.record(SyncTraceEvent.CARRIER_DISPATCH_WAIT, SyncTraceField.TRANSPORT to transport.toLong(), SyncTraceField.REASON to reason.toLong(), SyncTraceField.COUNT to count.toLong())
        }
    }

    fun mmsCleanup(marked: Long, unlinked: Long, pending: Long) {
        if (!SyncDiagnostics.enabled) return
        SyncDiagnostics.record(
            SyncTraceEvent.GATEWAY_PROGRESS,
            SyncTraceField.PHASE to MMS_CLEANUP_PHASE,
            SyncTraceField.COUNT to marked,
            SyncTraceField.PROCESSED to unlinked,
            SyncTraceField.PENDING to pending,
        )
    }

    fun rcsSweep(considered: Int, skipped: Int, complete: Int, incomplete: Int, aborted: Int, pages: Int, durationMs: Long, rpcEntered: Int = 0) {
        if (!SyncDiagnostics.enabled) return
        val fields = mutableListOf(
            SyncTraceField.ROWS to considered.toLong(),
            SyncTraceField.COUNT to skipped.toLong(),
            SyncTraceField.PROCESSED to complete.toLong(),
            SyncTraceField.PENDING to incomplete.toLong(),
            SyncTraceField.UNAVAILABLE to aborted.toLong(),
            SyncTraceField.PAGE_QUERIES to pages.toLong(),
            SyncTraceField.DURATION_MS to durationMs,
        )
        // Appended only when non-zero so records from builds without the field stay byte-identical.
        if (rpcEntered != 0) fields += SyncTraceField.RPC_ENTERED to rpcEntered.toLong()
        SyncDiagnostics.record(SyncTraceEvent.RCS_SWEEP, *fields.toTypedArray())
    }

    fun linkReadiness(trigger: Long, indexOutcome: Long, durationMs: Long, success: Boolean) {
        if (!SyncDiagnostics.enabled) return
        SyncDiagnostics.record(
            SyncTraceEvent.LINK_READINESS,
            SyncTraceField.TRIGGER to trigger,
            SyncTraceField.INDEX_OUTCOME to indexOutcome,
            SyncTraceField.DURATION_MS to durationMs,
            SyncTraceField.SUCCESS to if (success) 1L else 0L,
        )
    }

    internal data class GatewayReadiness(val ready: Boolean, val backfillPending: Boolean)

    /** Parses the readiness JSON already returned by the native compaction-state call. */
    fun gatewayReadiness(json: String): GatewayReadiness? {
        if (!SyncDiagnostics.enabled) return null
        return try {
            val value = org.json.JSONObject(json)
            val ready = value.opt("contacts_ready") as? Boolean ?: return null
            GatewayReadiness(ready, value.optString("state") == "backfill_pending")
        } catch (_: Exception) {
            null
        }
    }

    fun gateway(received: Long, snapshotReceived: Long, progressed: Long, uploaded: Long, snapshotRemaining: Long, readiness: GatewayReadiness?) {
        if (!SyncDiagnostics.enabled) return
        val fields = mutableListOf(
            SyncTraceField.STAGE to SyncDiagnosticStage.GATEWAY,
            SyncTraceField.ROWS to received,
            SyncTraceField.PENDING to snapshotReceived,
            SyncTraceField.PROCESSED to progressed,
            SyncTraceField.COUNT to uploaded,
            SyncTraceField.REMAINING to snapshotRemaining,
        )
        readiness?.let {
            fields += SyncTraceField.READY to if (it.ready) 1 else 0
            fields += SyncTraceField.BACKFILL_PENDING to if (it.backfillPending) 1 else 0
        }
        SyncDiagnostics.record(SyncTraceEvent.GATEWAY_PROGRESS, *fields.toTypedArray())
    }

    fun contact(full: Boolean, report: ContactPassReport, providerReads: Int = 0, providerDurationMs: Long = 0) {
        if (!SyncDiagnostics.enabled) return
        val fields = mutableListOf(
            SyncTraceField.STAGE to if (full) SyncDiagnosticStage.CONTACT_FULL else SyncDiagnosticStage.CONTACT_INCREMENTAL,
            SyncTraceField.ROWS to report.observed.toLong(),
            SyncTraceField.CAPTURED to report.captured.toLong(),
            SyncTraceField.PROCESSED to (report.applied + report.deleted + report.failed + report.outcomeUnknown).toLong(),
            SyncTraceField.MORE to if (report.more) 1L else 0L,
            SyncTraceField.SUCCESS to if (report.outcome == ContactPassReport.Outcome.COMPLETED) 1L else 0L,
        )
        // Appended only when non-zero so records from builds without the provider split stay byte-identical.
        if (providerReads != 0) fields += SyncTraceField.PROVIDER_READS to providerReads.toLong()
        if (providerDurationMs != 0L) fields += SyncTraceField.PROVIDER_DURATION_MS to providerDurationMs
        SyncDiagnostics.record(SyncTraceEvent.CONTACT_PROGRESS, *fields.toTypedArray())
    }

    internal data class SocketFrameCounts(val ready: Int = 0, val event: Int = 0, val resync: Int = 0, val other: Int = 0)

    fun socket(state: RemoteMessagingStatus, reconnects: Int, frames: SocketFrameCounts = SocketFrameCounts()) {
        if (!SyncDiagnostics.enabled) return
        val reason = when (state) {
            RemoteMessagingStatus.CONNECTED -> SyncDiagnosticReason.CONNECTED
            RemoteMessagingStatus.RECONNECTING -> SyncDiagnosticReason.RECONNECTING
            RemoteMessagingStatus.LOCKED -> SyncDiagnosticReason.LOCKED
        }
        SyncDiagnostics.record(
            SyncTraceEvent.SOCKET_STATE,
            SyncTraceField.STAGE to SyncDiagnosticStage.SOCKET,
            SyncTraceField.REASON to reason,
            SyncTraceField.COUNT to reconnects.toLong(),
            SyncTraceField.ROWS to frames.ready.toLong(),
            SyncTraceField.CAPTURED to frames.event.toLong(),
            SyncTraceField.PROCESSED to frames.resync.toLong(),
            SyncTraceField.PENDING to frames.other.toLong(),
        )
    }

    fun notification(active: Int, reconciled: Int, dismissed: Int) {
        if (!SyncDiagnostics.enabled) return
        SyncDiagnostics.record(
            SyncTraceEvent.NOTIFICATION_PROGRESS,
            SyncTraceField.STAGE to SyncDiagnosticStage.NOTIFICATION,
            SyncTraceField.ROWS to active.toLong(),
            SyncTraceField.PROCESSED to reconciled.toLong(),
            SyncTraceField.COUNT to dismissed.toLong(),
        )
    }
}
