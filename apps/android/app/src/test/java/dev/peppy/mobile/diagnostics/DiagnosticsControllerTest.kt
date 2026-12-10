package dev.peppy.mobile.diagnostics

import androidx.test.core.app.ApplicationProvider
import org.junit.After
import org.junit.Assert.*
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsControllerTest {
    private val context = ApplicationProvider.getApplicationContext<android.content.Context>()

    @After fun resetController() {
        DiagnosticsController.setEnabled(false)
        context.getSharedPreferences("diagnostics", android.content.Context.MODE_PRIVATE).edit().clear().commit()
    }

    @Test fun preferenceDefaultsOffAndPersistsRuntimeToggle() {
        context.getSharedPreferences("diagnostics", android.content.Context.MODE_PRIVATE).edit().clear().commit()
        val preferences = DiagnosticsPreferences(context)
        assertFalse(preferences.enabled())

        preferences.setEnabled(true)

        assertTrue(DiagnosticsPreferences(context).enabled())
    }

    @Test fun controllerExposesDefaultOffAndToggleState() {
        DiagnosticsPreferences(context).setEnabled(false)
        DiagnosticsController.initialize(context)
        assertFalse(DiagnosticsController.state.value.enabled)

        DiagnosticsController.setEnabled(true)

        assertTrue(DiagnosticsController.state.value.enabled)
    }
}
