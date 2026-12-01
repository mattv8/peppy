package dev.peppy.mobile

/** Optional sideload hook for newly journaled gateway commands. */
object RcsSendWake {
    @Volatile
    var listener: ((Boolean) -> Unit)? = null

    fun notifyCommandsJournaled(commandsProgressed: Boolean) {
        listener?.invoke(commandsProgressed)
    }
}
