package dev.peppy.mobile.googlemessages

import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class LinkEngineTest {
    @Test
    fun `read methods default to unavailable`() {
        val handle = object : LinkHandle {
            override fun pair(cookiesJson: ByteArray) = Unit
            override fun relink() = Unit
            override fun run() = Unit
            override fun checkHealth() = 0L
            override fun unlink() = Unit
            override fun stop() = Unit
            override fun close() = Unit
            override fun status() = ""
        }
        val unavailable = """{"code":"unavailable"}"""
        assertEquals(unavailable, handle.markConversationRead("{}"))
        assertEquals(unavailable, handle.pendingConversationReadMarkers())
        assertEquals(unavailable, handle.confirmConversationReadMarkers("{}"))
    }

    @Test
    fun `parse retains empty stop code and sequence`() {
        val status = LinkStatus.parse("""{"seq":7,"state":"linked","stop_code":"","ignored":true}""")

        assertEquals(7, status.seq)
        assertEquals("", status.stopCode)
    }

    @Test
    fun `parse malformed JSON fails closed`() {
        val status = LinkStatus.parse("{")

        assertEquals("unknown", status.state)
        assertEquals("unknown", status.stopCode)
    }
}
