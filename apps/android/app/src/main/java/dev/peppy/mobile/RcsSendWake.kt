package dev.peppy.mobile

/** Optional sideload hook for newly journaled gateway commands and local conversation captures. */
object RcsSendWake {
    @Volatile
    var listener: ((Boolean) -> Unit)? = null
    @Volatile var proofBlockedListener: ((Set<String>) -> Unit)? = null
    @Volatile var localCaptureListener: (() -> Unit)? = null

    fun notifyProofBlocked(commandIds: Set<String>) { proofBlockedListener?.invoke(commandIds) }

    fun notifyCommandsJournaled(commandsProgressed: Boolean) {
        listener?.invoke(commandsProgressed)
    }

    fun notifyLocalConversationsCaptured() {
        localCaptureListener?.invoke()
    }
}
