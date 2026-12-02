package dev.peppy.mobile

import org.junit.Assert.assertEquals
import org.junit.Test

class RcsSendWakeTest {
    @Test
    fun proofBlockedNotifiesListenerAndAllowsNoListener() {
        val ids = setOf("command")
        var received: Set<String>? = null
        try {
            RcsSendWake.proofBlockedListener = { received = it }
            RcsSendWake.notifyProofBlocked(ids)
            assertEquals(ids, received)
            RcsSendWake.proofBlockedListener = null
            RcsSendWake.notifyProofBlocked(ids)
        } finally {
            RcsSendWake.proofBlockedListener = null
        }
    }
}
