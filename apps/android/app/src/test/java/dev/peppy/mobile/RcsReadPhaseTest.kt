package dev.peppy.mobile

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsReadPhaseTest {
    @Test fun `a closed gate makes no core lookup and no wake, even with a sweep pending`() {
        var lookups = 0
        var wakes = 0
        rcsReadPhaseWakes(
            gate = { false },
            pending = { lookups += 1; true },
            sweepPending = { true },
            wake = { wakes += 1 },
        )
        assertEquals(0, lookups)
        assertEquals(0, wakes)
    }

    @Test fun `an open gate with pending effects wakes once`() {
        var wakes = 0
        rcsReadPhaseWakes(gate = { true }, pending = { true }, sweepPending = { false }, wake = { wakes += 1 })
        assertEquals(1, wakes)
    }

    @Test fun `an open gate with nothing pending and no sweep does not wake`() {
        var wakes = 0
        rcsReadPhaseWakes(gate = { true }, pending = { false }, sweepPending = { false }, wake = { wakes += 1 })
        assertEquals(0, wakes)
    }

    @Test fun `an open gate with nothing pending and a sweep pending wakes once`() {
        var wakes = 0
        rcsReadPhaseWakes(gate = { true }, pending = { false }, sweepPending = { true }, wake = { wakes += 1 })
        assertEquals(1, wakes)
    }

    @Test fun `the production gate is closed when READ_SMS is not granted`() {
        val context: Context = ApplicationProvider.getApplicationContext()
        assertFalse(rcsReadSyncPermitted(context))
    }
}
