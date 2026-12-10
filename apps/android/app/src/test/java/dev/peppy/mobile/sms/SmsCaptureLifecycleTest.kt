package dev.peppy.mobile.sms

import dev.peppy.mobile.SmsCaptureSummary
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SmsCaptureLifecycleTest {
    @Test
    fun onlyDurableCapturesScheduleGatewayUpload() {
        assertFalse(shouldScheduleGatewayUpload(SmsCaptureSummary()))
        assertFalse(shouldScheduleGatewayUpload(SmsCaptureSummary(more = true, providerError = true)))
        assertTrue(shouldScheduleGatewayUpload(SmsCaptureSummary(captured = 1)))
    }
}
