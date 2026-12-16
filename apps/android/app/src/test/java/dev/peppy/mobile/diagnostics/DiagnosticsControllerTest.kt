package dev.peppy.mobile.diagnostics

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsControllerTest {
    private val context = ApplicationProvider.getApplicationContext<Context>()

    @Test fun legacyDisabledMarkerRejectsConsentUntilNewBinding() {
        val raw = context.getSharedPreferences("diagnostics", Context.MODE_PRIVATE)
        raw.edit().clear().putBoolean("enabled", false).commit()
        val preferences = DiagnosticsPreferences(context)
        assertFalse(preferences.legacyAllowsAutoShare())
        assertTrue(preferences.commitAutoShareState("stream"))
        assertTrue(preferences.legacyAllowsAutoShare())
        assertFalse(raw.contains("enabled"))
    }

    @Test fun removalFencePersistsUntilExplicitlyCleared() {
        val preferences = DiagnosticsPreferences(context)
        assertTrue(preferences.setRemovalPending(true))
        assertTrue(DiagnosticsPreferences(context).removalPending())
        assertTrue(preferences.setRemovalPending(false))
        assertFalse(DiagnosticsPreferences(context).removalPending())
    }
}
