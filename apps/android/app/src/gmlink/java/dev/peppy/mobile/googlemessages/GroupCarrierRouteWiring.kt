package dev.peppy.mobile.googlemessages

import uniffi.peppy_mobile_bindings.NativePendingGroupCarrierRoute

internal fun runGroupCarrierRoute(
    command: RcsNativeCommand,
    budget: GroupCarrierRouteBudget,
    execute: () -> RcsNativeSendOutcome,
    requestHandoff: () -> Unit,
    retry: () -> Unit,
) {
    if (!budget.spend(command.commandId)) return
    val outcome = try {
        execute()
    } catch (interrupted: InterruptedException) {
        Thread.currentThread().interrupt()
        throw interrupted
    } catch (_: Exception) {
        RcsNativeSendOutcome.REFUSED
    }
    // A phone rule hold spends nothing: the probe's credit comes back, and no handoff or retry is armed.
    if (outcome == RcsNativeSendOutcome.HELD) {
        budget.refund(command.commandId)
        return
    }
    if (outcome == RcsNativeSendOutcome.CARRIER_ONLY) requestHandoff()
    else if (budget.admits(command.commandId)) retry()
}

internal fun <T> pendingGroupCarrierRouteForBatch(
    client: T,
    hasGroupMms: () -> Boolean,
    currentRouteId: () -> String?,
    nowMs: Long,
    list: (T, String, Long) -> NativePendingGroupCarrierRoute,
): NativePendingGroupCarrierRoute? {
    return try {
        if (!hasGroupMms()) return null
        val routeId = currentRouteId() ?: return null
        list(client, routeId, nowMs)
    } catch (interrupted: InterruptedException) {
        Thread.currentThread().interrupt()
        throw interrupted
    } catch (_: Exception) {
        null
    }
}

internal fun appendGroupCarrierRouteProbe(
    candidates: List<RcsNativeCommand>,
    budget: GroupCarrierRouteBudget,
    pending: NativePendingGroupCarrierRoute,
    record: (String, Long) -> Unit,
): List<RcsNativeCommand> {
    if (pending.unproven > 0u) record("group_unproven", pending.unproven.toLong())
    val probe = pending.probes.firstOrNull { budget.admits(it.commandId) }
    if (probe == null) {
        if (pending.probes.isNotEmpty()) record("carrier_route_budget", 0L)
        return candidates
    }
    return candidates + RcsNativeCommand(probe.commandId, probe.conversationId, "", probe.subscriptionId)
}
