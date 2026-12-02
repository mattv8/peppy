package dev.peppy.mobile

/** Optional sideload hook for newly journaled gateway commands. */
object RcsSendWake {
    @Volatile
    var listener: ((Boolean) -> Unit)? = null
    @Volatile var proofBlockedListener: ((Set<String>) -> Unit)? = null

    fun notifyProofBlocked(commandIds: Set<String>) { proofBlockedListener?.invoke(commandIds) }

    fun notifyCommandsJournaled(commandsProgressed: Boolean) {
        listener?.invoke(commandsProgressed)
    }
}
