package dev.peppy.mobile.gateway

import android.Manifest
import android.content.ComponentName
import android.provider.Settings
import dev.peppy.mobile.GatewayDispatchPolicy
import dev.peppy.mobile.NotificationMirrorService
import dev.peppy.mobile.NotificationReconciliation
import dev.peppy.mobile.NotificationTestCapture
import dev.peppy.mobile.NotificationTestCaptureResult
import dev.peppy.mobile.sms.DispatchSummary
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeNotificationCapture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class GatewayPolicyHostTest : GatewayTestBase() {
    @Test
    fun concurrentHostsPreserveOptOutAndUnrelatedSettingsDuringMigration() {
        enrollAndUnlock()
        context.getSharedPreferences("peppy-notification-mirroring", 0).edit().putBoolean("master", true).commit()
        val lock = requireNotNull(GatewayPolicyHost::class.java.getDeclaredField("settingsLock").apply { isAccessible = true }.get(null))
        val started = CountDownLatch(2)
        val executor = Executors.newFixedThreadPool(2)
        try {
            val writes = synchronized(lock) {
                listOf(
                    executor.submit { started.countDown(); GatewayPolicyHost(context).mirroringEnabled = false },
                    executor.submit { started.countDown(); GatewayPolicyHost(context).mirroringWifiOnly = true },
                ).also { assertTrue(started.await(5, TimeUnit.SECONDS)) }
            }
            writes.forEach { it.get(10, TimeUnit.SECONDS) }
            val policy = GatewayPolicyHost(context)
            assertFalse(policy.mirroringEnabled)
            assertTrue(policy.mirroringWifiOnly)
            assertFalse(policy.decision()?.captureNotification == true)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun disabledSmsPolicyDoesNotReachNewDispatch() {
        grant(Manifest.permission.SEND_SMS)
        val client = enrollAndUnlock()
        val settings = client.gatewaySettings()
        settings.smsSyncEnabled = false
        client.setGatewaySettings(settings)

        var dispatched = false
        val result = GatewayDispatchPolicy.sms(GatewayPolicyHost(context).decision(smsAvailable = true)?.captureSms == true) {
            dispatched = true
            DispatchSummary(1, 0, 0, false)
        }
        assertFalse(dispatched)
        assertEquals(0, result.submitted)
    }

    @Test
    fun syntheticTestCaptureIsOneMarkedRecordAndRejectsLockedOrPolicyStates() {
        assertEquals(NotificationTestCaptureResult.LOCKED, NotificationTestCapture.capture(null, permitted = true, enqueue = {}))
        val client = enrollAndUnlock()
        assertEquals(NotificationTestCaptureResult.POLICY_BLOCKED, NotificationTestCapture.capture(client, permitted = false, enqueue = {}))

        var enqueues = 0
        assertEquals(NotificationTestCaptureResult.CAPTURED, NotificationTestCapture.capture(client, permitted = true, enqueue = { enqueues++ }, id = "one"))
        val snapshot = client.notificationSnapshot().notifications
        assertEquals(1, snapshot.size)
        assertEquals(NotificationTestCapture.SYNTHETIC_KEY, snapshot.single().target.notificationKey)
        assertTrue(snapshot.single().dismissible)
        assertEquals(1, enqueues)
        assertEquals(NotificationTestCaptureResult.ALREADY_QUEUED, NotificationTestCapture.capture(client, permitted = true, enqueue = { enqueues++ }, id = "two"))
        assertEquals(1, client.notificationSnapshot().notifications.size)
        assertTrue(!NotificationReconciliation.shouldRemoveAbsentSnapshot(NotificationTestCapture.SYNTHETIC_KEY))
    }

    @Test
    fun markReadDecisionNeedsSettingMirroringAndAndroid9() {
        enrollAndUnlock()
        grantListenerAccess()
        val policy = GatewayPolicyHost(context)
        fun applies() = policy.decision(notificationIsSilent = false)?.applyNotificationMarkRead == true

        assertFalse(applies())
        policy.setNotificationMarkReadEnabled(true)
        assertFalse(applies())
        policy.mirroringEnabled = true
        assertTrue(applies())
        assertEquals(true, policy.notificationMarkReadEnabledOrNull())
        policy.setNotificationMarkReadEnabled(false)
        assertFalse(applies())
        assertEquals(false, policy.notificationMarkReadEnabledOrNull())
    }

    /** Below Android 9 the host reports no mark-read capability, even with the setting on and access granted. */
    @Config(sdk = [26])
    @Test
    fun markReadDecisionIsOffBelowAndroid9() {
        enrollAndUnlock()
        grantListenerAccess()
        val policy = GatewayPolicyHost(context)
        policy.mirroringEnabled = true
        policy.setNotificationMarkReadEnabled(true)

        assertFalse(policy.decision(notificationIsSilent = false)?.applyNotificationMarkRead == true)
    }

    private fun grantListenerAccess() {
        Settings.Secure.putString(
            context.contentResolver,
            "enabled_notification_listeners",
            ComponentName(context, NotificationMirrorService::class.java).flattenToString(),
        )
    }

    @Test
    fun syntheticTestCaptureCanBeDismissedAndCapturedAgain() {
        val client = enrollAndUnlock()
        val realKey = "0|com.example.chat|1|null|10001"
        client.captureNotification(NativeNotificationCapture(
            realKey, "$realKey:1", "com.example.chat", "Chat", "Morgan", "Lunch?", null, System.currentTimeMillis(), true, null, false,
        ))
        assertEquals(NotificationTestCaptureResult.CAPTURED, NotificationTestCapture.capture(client, permitted = true, enqueue = {}))

        client.notificationSnapshot().notifications.forEach { client.dismissNotification(it.target) }
        assertEquals(1, NotificationTestCapture.applyDismissals(client))
        assertEquals(listOf(realKey), client.notificationSnapshot().notifications.map { it.target.notificationKey })
        assertEquals(1, client.pendingNotificationDismissals(50uL).size)
        assertEquals(0, NotificationTestCapture.applyDismissals(client))
        assertEquals(NotificationTestCaptureResult.CAPTURED, NotificationTestCapture.capture(client, permitted = true, enqueue = {}))
    }

    @Test
    fun syntheticTestCaptureUpdatesLegacyNonDismissibleRecord() {
        val client = enrollAndUnlock()
        client.captureNotification(NativeNotificationCapture(
            NotificationTestCapture.SYNTHETIC_KEY, "${NotificationTestCapture.SYNTHETIC_KEY}:legacy",
            "dev.peppy.mobile.synthetic", "Peppy test", "Peppy test notification",
            "This is a safe test record.", "peppy_test", System.currentTimeMillis(), false, null, false,
        ))
        val legacyLifetime = client.notificationSnapshot().notifications.single().target.lifetime

        assertEquals(NotificationTestCaptureResult.CAPTURED, NotificationTestCapture.capture(client, permitted = true, enqueue = {}))
        val updated = client.notificationSnapshot().notifications.single()
        assertTrue(updated.dismissible)
        assertEquals(legacyLifetime, updated.target.lifetime)
    }
}
