package dev.peppy.mobile.diagnostics

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class DiagnosticsSettingsStateTest {
    @Test
    fun retainedLogsEnableSaveAndClear() {
        val actions = diagnosticsActions(DiagnosticsState(bytes = 128, dropped = 3))
        assertTrue(actions.canSave)
        assertTrue(actions.canClear)
        assertEquals("128 B", diagnosticsSize(128))
    }

    @Test
    fun emptyDiagnosticsDisablesLogActions() {
        val actions = diagnosticsActions(DiagnosticsState())
        assertFalse(actions.canSave)
        assertFalse(actions.canClear)
    }

    @Test
    fun saveCopiesCurrentSnapshot() = runBlocking {
        val output = ByteArrayOutputStream()
        var cleaned = false
        val saved = copyDiagnosticsSnapshot(
            openInput = { ByteArrayInputStream("snapshot".toByteArray()) },
            openOutput = { output }, isCurrent = { true }, cleanup = { cleaned = true },
        )
        assertTrue(saved)
        assertEquals("snapshot", output.toString())
        assertFalse(cleaned)
    }

    @Test
    fun staleSnapshotRemovesPartialOutput() = runBlocking {
        var checks = 0
        var cleaned = false
        val saved = copyDiagnosticsSnapshot(
            openInput = { ByteArrayInputStream(ByteArray(32)) },
            openOutput = { ByteArrayOutputStream() }, isCurrent = { ++checks < 3 }, cleanup = { cleaned = true },
        )
        assertFalse(saved)
        assertTrue(cleaned)
    }

    @Test
    fun failedWriteRemovesPartialOutput() = runBlocking {
        var cleaned = false
        val saved = copyDiagnosticsSnapshot(
            openInput = { ByteArrayInputStream(byteArrayOf(1)) },
            openOutput = { throw java.io.IOException("failed") }, isCurrent = { true }, cleanup = { cleaned = true },
        )
        assertFalse(saved)
        assertTrue(cleaned)
    }

    @Test
    fun cancellationRemovesPartialOutputAndPropagates() = runBlocking {
        var cleaned = false
        try {
            copyDiagnosticsSnapshot(
                openInput = { ByteArrayInputStream(byteArrayOf(1)) },
                openOutput = { throw CancellationException("cancelled") },
                isCurrent = { true },
                cleanup = { cleaned = true },
            )
            fail("Cancellation must propagate")
        } catch (_: CancellationException) {
            assertTrue(cleaned)
        }
    }

    @Test
    fun feedbackReferenceMustBeValid() {
        assertEquals("https://peppy.pro/feedback#report=PEPPY-23456789", diagnosticsFeedbackUrl("PEPPY-23456789"))
        assertEquals("https://peppy.pro/feedback", diagnosticsFeedbackUrl("PEPPY-INVALID!"))
        assertEquals("https://peppy.pro/feedback", diagnosticsFeedbackUrl(null))
    }
}
