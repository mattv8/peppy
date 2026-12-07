package dev.peppy.mobile.googlemessages

internal class GroupCarrierRouteBudget(
    private val elapsedMs: () -> Long,
    private val initialCredits: Int = 3,
    private val refillIntervalMs: Long = 600_000L,
    private val maxTracked: Int = 128,
) {
    private data class Entry(var credits: Int, var lastProbeMs: Long)
    private val entries = LinkedHashMap<String, Entry>()

    @Synchronized fun retainPending(commandIds: Set<String>) {
        entries.keys.retainAll(commandIds)
    }

    @Synchronized fun admits(commandId: String): Boolean =
        entries[commandId]?.let { it.credits > 0 } ?: (entries.size < maxTracked && initialCredits > 0)

    @Synchronized fun spend(commandId: String): Boolean {
        if (!admits(commandId)) return false
        val now = elapsedMs()
        val entry = entries.getOrPut(commandId) { Entry(initialCredits, now) }
        entry.credits--
        entry.lastProbeMs = now
        return true
    }

    /**
     * Gives back one debit of a probe that a phone rule held: a hold is not an attempt that failed. Once the probe is
     * fully credited again it holds no slot, so its entry is dropped; a partly spent entry keeps its real debits.
     */
    @Synchronized fun refund(commandId: String) {
        val entry = entries[commandId] ?: return
        entry.credits += 1
        if (entry.credits >= initialCredits) entries.remove(commandId)
    }

    @Synchronized fun proofBlocked(commandIds: Set<String>) {
        val now = elapsedMs()
        commandIds.forEach { id ->
            val entry = entries[id]
            if (entry != null && entry.credits == 0 && now >= entry.lastProbeMs &&
                now - entry.lastProbeMs >= refillIntervalMs
            ) entry.credits = 1
        }
    }
}
