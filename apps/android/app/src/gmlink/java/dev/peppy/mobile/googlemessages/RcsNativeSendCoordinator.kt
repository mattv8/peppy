package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.recordGoogleMessagesLinkEvent
import java.util.concurrent.atomic.AtomicBoolean

/** Caller-thread-only coordinator for one trusted, ticket-bound native RCS operation. */
internal class RcsNativeSendCoordinator(
    private val go: RcsNativeGoOperation,
    private val coreLeaseFactory: RcsNativeCoreLeaseFactory,
    private val routeReader: RcsNativeRouteReader,
    private val clock: RcsNativeClock,
    private val canonicalizerRevision: Int,
    private val routeChangeRevoker: RcsNativeRouteChangeRevoker,
    private val onRefusalRecorded: () -> Unit = {},
    private val hasActiveReceiveLane: (String) -> Boolean = { true },
    private val onReceiveLaneReopened: (String) -> Unit = {},
) {
    private val executing = AtomicBoolean(false)

    fun execute(command: RcsNativeCommand): RcsNativeSendOutcome {
        if (!executing.compareAndSet(false, true)) return RcsNativeSendOutcome.REFUSED
        val trace = GroupSendTrace().apply { group = command.carrierRouteSubscriptionId != null }
        try {
            val outcome = attempt(command, trace)
            if (trace.group) recordGroupSend(outcome, trace.reason) else recordDirectSend(outcome, trace.reason)
            return outcome
        } finally {
            executing.set(false)
        }
    }

    private fun attempt(command: RcsNativeCommand, trace: GroupSendTrace): RcsNativeSendOutcome {
        var ticketId: String? = null
        var lease: RcsNativeCoreLease? = null
        var preparation: RcsNativePreparation? = null
        var committed: RcsNativeCommittedHandle? = null
        var admitted = false
        var ticketOutstanding = false
        var routeChangeRegistration: AutoCloseable? = null
        var reopenedReceiveLane: String? = null
        try {
            trace.reason = if (trace.group) "refused" else "route_unavailable"
            val route = routeReader.currentRoute() ?: return RcsNativeSendOutcome.REFUSED
            trace.reason = if (trace.group) "refused" else "owner_not_current"
            if (go.ownerGeneration() <= 0 || !go.isCurrent()) return RcsNativeSendOutcome.REFUSED
            val routeOnly = command.carrierRouteSubscriptionId != null
            if (routeOnly && route.routeId != command.carrierRouteSubscriptionId) return trace.refused("route_not_current")
            trace.reason = if (routeOnly) "refused" else "group_context_failed"
            val observedAtMs = clock.wallTimeMs()
            // A Live group passes its stored member digest to Go as advisory input; a 1:1 target passes null.
            val groupDigest = if (routeOnly) null else coreLeaseFactory.groupMemberDigest(command.conversationId)
            // Group identity is known before prepare, so prepare-time and lease refusals carry group codes.
            val group = groupDigest != null
            trace.group = routeOnly || group
            trace.reason = "prepare_failed"
            val prepared = go.prepare(command, canonicalizerRevision, route, groupDigest).also {
                ticketId = it.ticketId
                ticketOutstanding = it.ticketId.isNotEmpty()
            }
            if (!prepared.valid()) return trace.refused("prepare_invalid")
            trace.reason = "lease_failed"
            routeChangeRegistration = routeChangeRevoker.register(route) { go.revoke(prepared.ticketId) }
            lease = coreLeaseFactory.acquire(prepared.ticketId) { go.revoke(prepared.ticketId) }
                ?: return trace.refused("lease_refused")

            trace.reason = "context_failed"
            val tuple = lease.nextContextTuple(prepared.runIncarnation, prepared.runGeneration, prepared.streamEpoch, prepared.pairingEvidenceId)
            // A group binds the proved revision; its proof time is refreshed by the re-proof below, not by a new revision.
            val revision = if (group) lease.provedGroupMemberRevision(command.conversationId) ?: return trace.refused("group_not_proved")
                else lease.nextMappingRevision(command.conversationId)
            trace.reason = "route_binding_failed"
            val routeObservation = go.bindRoute(prepared.ticketId, tuple, revision, observedAtMs)
            if (routeOnly) {
                trace.reason = "mapping_failed"
                if (!lease.verifyGroupCarrierRoute(command.commandId, routeObservation)) return trace.refused("route_not_current")
                trace.reason = "carrier_route"
                return RcsNativeSendOutcome.CARRIER_ONLY
            }
            // Both targets advance the same link context; only the 1:1 route is verified as a mapping.
            trace.reason = "mapping_failed"
            val routeCurrent = if (group) lease.verifyGroupRoute(routeObservation)
                else lease.verifyMapping(routeObservation) == RcsNativeMappingVerification.GoogleConversationAmbiguous
            if (!routeCurrent) return trace.refused("route_not_current")
            trace.reason = "classification_failed"
            val target = if (group) lease.classifyGroupTarget(command.conversationId, prepared.candidateSnapshotJson)
                else go.classifyTarget(prepared.ticketId) { snapshot ->
                    lease.classifyTarget(command.conversationId, command.recipient, snapshot)
                } ?: return trace.refused("target_refused")
            if (target is RcsNativeTarget.CarrierOnly && !group) return RcsNativeSendOutcome.CARRIER_ONLY
            if (target !is RcsNativeTarget.Found) return trace.refused("target_refused")
            trace.reason = "target_binding_failed"
            val observation = go.bindTarget(prepared.ticketId, target.googleConversationId, target.snapshotToken)
            trace.reason = "mapping_failed"
            if (group) {
                // Core pauses the group on a roster change and admitted nothing, so there is no ledger row to refuse.
                when (lease.verifyGroupObservation(observation)) {
                    RcsNativeGroupVerification.Proven -> Unit
                    RcsNativeGroupVerification.MembersChanged -> return RcsNativeSendOutcome.MEMBERS_CHANGED
                    RcsNativeGroupVerification.Refused -> return trace.refused("proof_refused")
                }
            } else {
                val hadLane = runCatching { hasActiveReceiveLane(target.googleConversationId) }.getOrDefault(true)
                val verification = lease.verifySendMapping(command.commandId, observation)
                if (verification != RcsNativeMappingVerification.Mapped) {
                    if (verification == RcsNativeMappingVerification.RetiredRefused) notifyRefusalRecorded()
                    return trace.refused("target_mapping_refused")
                }
                if (!hadLane && runCatching { hasActiveReceiveLane(target.googleConversationId) }.getOrDefault(false)) {
                    reopenedReceiveLane = target.googleConversationId
                }
            }
            trace.reason = "facts_failed"
            preparation = lease.prepare(command.commandId, clock.wallTimeMs())
            if (!go.bindFacts(prepared.ticketId, preparation.factsJson)) return trace.refused("facts_refused")
            val beginTimestamp = clock.wallTimeMs()
            val began = try {
                preparation.begin(observation, beginTimestamp)
            } catch (interrupted: InterruptedException) {
                Thread.currentThread().interrupt()
                return recordOutcomeUnknown(lease)
            } catch (_: Exception) {
                return recordOutcomeUnknown(lease)
            }
            val commitHandle = when (began) {
                RcsNativeBeginResult.KnownRefused -> return trace.refused("begin_refused")
                RcsNativeBeginResult.MembersChanged -> return RcsNativeSendOutcome.MEMBERS_CHANGED
                RcsNativeBeginResult.RuleHeld -> return RcsNativeSendOutcome.HELD
                RcsNativeBeginResult.DurabilityUnknown -> return recordOutcomeUnknown(lease)
                is RcsNativeBeginResult.Committed -> began.handle
            }
            committed = commitHandle
            admitted = true
            trace.reason = "route_recheck_failed"
            val refreshed = routeReader.currentRoute()
            if (refreshed == null || !route.sameIdentity(refreshed) || !fresh(clock.wallTimeMs(), refreshed.observedAtMs) || !go.isCurrent()) {
                trace.reason = "route_recheck_refused"
                return recordRefusal(lease)
            }
            if (!lease.beforeEffect()) return recordOutcomeUnknown(lease)
            return when (go.commit(prepared.ticketId, commitHandle.exactCommitJson)) {
                RcsNativeCommitResult.Accepted -> if (
                    lease.recordTransportAcknowledged(commitHandle.tmpId, commitHandle.googleConversationId) &&
                    lease.recordSubmitted(commitHandle.tmpId, commitHandle.googleConversationId)
                ) RcsNativeSendOutcome.SUBMITTED else recordOutcomeUnknown(lease)
                RcsNativeCommitResult.Rejected -> {
                    trace.reason = "commit_rejected"
                    recordRefusal(lease)
                }
                RcsNativeCommitResult.MembersChanged -> recordMembersChanged(lease)
                RcsNativeCommitResult.OutcomeUnknown -> recordOutcomeUnknown(lease)
            }
        } catch (_: RcsNativeRuleHeld) {
            // Prepare was held before any admission or Google call; the ticket is revoked in finally.
            return RcsNativeSendOutcome.HELD
        } catch (_: RcsNativeMembersChanged) {
            // Prepare refused a group before any ticket was bound or any Google call was made.
            return if (command.carrierRouteSubscriptionId != null) RcsNativeSendOutcome.REFUSED else RcsNativeSendOutcome.MEMBERS_CHANGED
        } catch (interrupted: InterruptedException) {
            Thread.currentThread().interrupt()
            return if (admitted) recordOutcomeUnknown(lease) else RcsNativeSendOutcome.REFUSED
        } catch (_: Exception) {
            return if (admitted) recordOutcomeUnknown(lease) else RcsNativeSendOutcome.REFUSED
        } finally {
            runCatching { routeChangeRegistration?.close() }
            if (ticketOutstanding) ticketId?.let { runCatching { go.revoke(it) } }
            runCatching { committed?.close() }
            runCatching { preparation?.close() }
            runCatching { lease?.close() }
            reopenedReceiveLane?.let { runCatching { onReceiveLaneReopened(it) } }
        }
    }

    /** Records one bounded group outcome with a fixed reason code. No ids, members, or message content. */
    private fun recordGroupSend(outcome: RcsNativeSendOutcome, reason: String?) {
        val code = when (outcome) {
            RcsNativeSendOutcome.SUBMITTED -> "submitted"
            RcsNativeSendOutcome.CARRIER_ONLY -> if (reason == "carrier_route") reason else "refused"
            RcsNativeSendOutcome.MEMBERS_CHANGED -> "members_changed"
            RcsNativeSendOutcome.OUTCOME_UNKNOWN -> "outcome_unknown"
            RcsNativeSendOutcome.HELD -> "rule_held"
            RcsNativeSendOutcome.REFUSED -> reason ?: "refused"
        }
        recordGoogleMessagesLinkEvent(GROUP_SEND_KIND, code, 0L)
    }

    private fun recordDirectSend(outcome: RcsNativeSendOutcome, reason: String?) {
        val code = when (outcome) {
            RcsNativeSendOutcome.SUBMITTED -> "submitted"
            RcsNativeSendOutcome.CARRIER_ONLY -> "carrier_only"
            RcsNativeSendOutcome.OUTCOME_UNKNOWN -> "outcome_unknown"
            RcsNativeSendOutcome.MEMBERS_CHANGED -> "refused"
            RcsNativeSendOutcome.HELD -> "rule_held"
            RcsNativeSendOutcome.REFUSED -> reason ?: "refused"
        }
        recordGoogleMessagesLinkEvent(DIRECT_SEND_KIND, code, 0L)
    }

    private fun recordRefusal(lease: RcsNativeCoreLease, membersChanged: Boolean = false): RcsNativeSendOutcome {
        if (!lease.recordPreEffectRefusal(membersChanged)) return recordOutcomeUnknown(lease)
        notifyRefusalRecorded()
        return if (membersChanged) RcsNativeSendOutcome.MEMBERS_CHANGED else RcsNativeSendOutcome.REFUSED
    }

    private fun notifyRefusalRecorded() {
        runCatching(onRefusalRecorded)
            .onFailure { recordGoogleMessagesLinkEvent("link", "rcs_callback_failed", 0L) }
    }

    /** Go's `members_changed` at commit is a definite not-sent: core fails the attempt and pauses the group. */
    private fun recordMembersChanged(lease: RcsNativeCoreLease) =
        recordRefusal(lease, membersChanged = true)

    private fun recordOutcomeUnknown(lease: RcsNativeCoreLease?): RcsNativeSendOutcome {
        lease?.recordOutcomeUnknown()
        return RcsNativeSendOutcome.OUTCOME_UNKNOWN
    }

    private fun RcsNativePrepared.valid() = ticketId.isNotEmpty() && candidateSnapshotJson.isNotEmpty() && runIncarnation.isNotEmpty() && pairingEvidenceId.isNotEmpty() && runGeneration > 0u && streamEpoch > 0u

    private fun RcsNativeRouteEvidence.sameIdentity(other: RcsNativeRouteEvidence) =
        routeId == other.routeId && subscriptionId == other.subscriptionId && ownNumberRaw == other.ownNumberRaw && ownNumberSource == other.ownNumberSource && identityRegion == other.identityRegion

    private fun fresh(nowMs: Long, observedAtMs: Long): Boolean =
        observedAtMs >= 0 && nowMs >= observedAtMs && observedAtMs <= Long.MAX_VALUE - MAX_ROUTE_AGE_MS && nowMs <= observedAtMs + MAX_ROUTE_AGE_MS

    private companion object {
        const val MAX_ROUTE_AGE_MS = 30_000L
        const val GROUP_SEND_KIND = "group_send"
        const val DIRECT_SEND_KIND = "direct_send"
    }
}

/** One send's diagnostics: whether it targets a Live group, and the fixed reason of a group refusal. */
private class GroupSendTrace {
    var group = false
    var reason: String? = null

    fun refused(code: String): RcsNativeSendOutcome {
        reason = code
        return RcsNativeSendOutcome.REFUSED
    }
}
