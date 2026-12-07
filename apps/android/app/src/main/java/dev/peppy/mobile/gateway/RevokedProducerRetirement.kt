package dev.peppy.mobile.gateway

import android.content.Context
import uniffi.peppy_mobile_bindings.NativeClientInterface

/**
 * The revoked devices of this account, as read from the server roster. [Unavailable] means the roster could not be
 * read (a transport, HTTP or parse failure, or no self entry); it is never confused with an empty list.
 */
internal sealed interface RevokedRoster {
    data class Checked(val revokedIds: List<String>) : RevokedRoster
    data object Unavailable : RevokedRoster
}

/** Reads `GET /v1/devices` once. Network: call it only from the gateway pass, never on the main thread. */
internal fun loadRevokedRoster(context: Context): RevokedRoster {
    val devices = GatewayAccountHost.load(context)?.devices ?: return RevokedRoster.Unavailable
    return RevokedRoster.Checked(devices.filter { it.revoked }.map { it.id })
}

/**
 * The roster of one gateway pass. It is read at most once, on first use, and every step of that pass that needs the
 * roster shares the result, so the pass makes one `/v1/devices` request however many steps ask.
 */
internal class PassRevokedRoster(private val load: () -> RevokedRoster) {
    private var known: RevokedRoster? = null

    @Synchronized
    fun get(): RevokedRoster = known ?: load().also { known = it }
}

/** Runs [retire] with the revoked ids when there are any; with none, nothing is called. */
internal fun retireRevokedWriters(revoked: List<String>, retire: (List<String>) -> Unit) {
    if (revoked.isNotEmpty()) retire(revoked)
}

/**
 * Dispatch's revoked-writer check, unchanged in behaviour: retirement runs only for a roster that was read with revoked
 * devices. An unreadable roster proceeds to dispatch exactly as before, because this is not the phone-rules phase.
 */
internal fun retireRevokedForDispatch(
    roster: PassRevokedRoster,
    listed: Boolean,
    client: NativeClientInterface,
    nowMs: Long,
    retire: (List<String>) -> Unit,
) {
    if (!retirementCheckDue(listed = listed, client = client, nowMs = nowMs)) return
    val known = roster.get() as? RevokedRoster.Checked ?: return
    retireRevokedWriters(known.revokedIds, retire)
}

/**
 * The gmlink retirement closure. It loads the roster on first call and reuses it afterwards. It returns true once the
 * roster has loaded: `retire` then runs with the ids, which may be none (a local no-op), and the caller re-reads its
 * candidates. It returns false only when the roster could not be read, and the candidates then proceed unchanged. Kept
 * as it was before the phone rules, so the gmlink callers behave identically.
 */
internal fun cachedProducerRetirement(
    load: () -> List<String>?,
    retire: (List<String>) -> Unit,
): () -> Boolean {
    var loaded = false
    var revoked: List<String>? = null
    return {
        if (!loaded) {
            revoked = load()
            loaded = true
        }
        val ids = revoked
        if (ids == null) false else {
            retire(ids)
            true
        }
    }
}

internal fun cachedProducerRetirement(context: Context, client: NativeClientInterface): () -> Boolean =
    cachedProducerRetirement(
        load = { GatewayAccountHost.load(context)?.devices?.filter { it.revoked }?.map { it.id } },
        retire = { client.retireUnattemptedCommandsFromProducers(it) },
    )

/**
 * Re-reads after retirement so a candidate captured before the fence cannot reach admission. [retire] reports whether it
 * ran for a revoked device. A check is due for a non-empty listing and also when the fence reports a held command.
 */
internal fun <T> revocationCheckedCandidates(
    read: () -> List<T>,
    retire: () -> Boolean,
    client: NativeClientInterface,
    nowMs: Long,
): List<T> {
    val pending = read()
    if (!retirementCheckDue(listed = pending.isNotEmpty(), client = client, nowMs = nowMs) || !retire()) return pending
    return read()
}

/** A retirement check is due for a non-empty listing, or when the phone-rule fence holds any unattempted command. */
internal fun retirementCheckDue(listed: Boolean, client: NativeClientInterface, nowMs: Long): Boolean =
    listed || client.phoneRulesFenceAny(nowMs)
