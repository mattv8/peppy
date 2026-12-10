package dev.peppy.mobile

import android.app.Notification
import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.service.notification.StatusBarNotification
import android.util.Base64
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.notifications.NotificationAppMetadata
import dev.peppy.mobile.notifications.ResolvedNotificationAppMetadata
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements
import org.robolectric.shadows.ShadowApplicationPackageManager


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class NotificationExtractionTest {
    private val context: Context = ApplicationProvider.getApplicationContext()

    private fun sbn(notification: Notification, postTime: Long = 42L) = StatusBarNotification(
        "example.chat", "example.chat", 1, "tag", 1000, 0, 0, notification, android.os.Process.myUserHandle(), postTime,
    )

    @Test fun extractsPublicTitleTextAndStableInstance() {
        val notification = Notification.Builder(context, "test")
            .setContentTitle("Title").setContentText("Text").build()
        val captured = checkNotNull(NotificationExtraction.extract(context, sbn(notification)))
        assertEquals("Title", captured.title)
        assertEquals("Text", captured.text)
        assertTrue(captured.instance.endsWith(":42"))
    }

    @Test fun retainsListenerSilentRankingFactForPolicyEvaluation() {
        val notification = Notification.Builder(context, "test").setContentText("Text").build()
        assertTrue(checkNotNull(NotificationExtraction.extract(context, sbn(notification), isSilent = true)).isSilent)
    }

    @Test fun prefersNonemptyBigTextAndBoundsUtf8WithoutBrokenSurrogates() {
        val notification = Notification.Builder(context, "test").setContentTitle("😀".repeat(2000))
            .setContentText("").setStyle(Notification.BigTextStyle().bigText("expanded")).build()
        val captured = checkNotNull(NotificationExtraction.extract(context, sbn(notification)))
        assertEquals("expanded", captured.text)
        assertTrue(captured.title.toByteArray(Charsets.UTF_8).size + captured.text.toByteArray(Charsets.UTF_8).size <= 4096)
        assertEquals("x", NotificationExtraction.utf8Truncate("x\uD800", 10))
    }

    @Test fun utf8TruncationRespectsCodePointBoundariesAndSkipsLoneSurrogates() {
        val value = "A\u0080\u0800😀Z"
        val expected = listOf("", "A", "A", "A\u0080", "A\u0080", "A\u0080", "A\u0080\u0800",
            "A\u0080\u0800", "A\u0080\u0800", "A\u0080\u0800", "A\u0080\u0800😀", value)
        expected.forEachIndexed { limit, result -> assertEquals(result, NotificationExtraction.utf8Truncate(value, limit)) }
        assertEquals("AB😀C", NotificationExtraction.utf8Truncate("A\uD800B\uDC00😀C\uD800", 20))
        assertEquals("", NotificationExtraction.utf8Truncate("😀", 3))
    }

    @Test fun excludesOngoingGroupSummaryAndEmptyNotifications() {
        assertNull(NotificationExtraction.extract(context, sbn(Notification.Builder(context, "test").setOngoing(true).setContentText("x").build())))
        assertNull(NotificationExtraction.extract(context, sbn(Notification.Builder(context, "test").setGroupSummary(true).setContentText("x").build())))
        assertNull(NotificationExtraction.extract(context, sbn(Notification.Builder(context, "test").build())))
    }

    @Test fun syntheticTestCaptureUsesNeutralGenericUserVisibleFields() {
        val capture = NotificationTestCapture.syntheticCapture("one")
        assertEquals(NotificationTestCapture.SYNTHETIC_KEY, capture.notificationKey)
        assertEquals("${NotificationTestCapture.SYNTHETIC_KEY}:one", capture.instance)
        assertEquals("", capture.appName)
        assertEquals("New notification", capture.title)
        assertEquals("", capture.text)
        assertNull(capture.category)
        assertTrue(capture.dismissible)
        assertFalse(listOf(capture.appName, capture.title, capture.text).any { it.contains("Peppy", ignoreCase = true) })
    }

    @Test fun masterDefaultsOff() {
        context.getSharedPreferences("peppy-notification-mirroring", Context.MODE_PRIVATE).edit().clear().commit()
        assertTrue(!NotificationMirrorPreferences.enabled(context))
    }

    @Test fun removingOldInstanceIsNotBlockedByImmediateSameKeyRepost() {
        val notification = Notification.Builder(context, "test").setContentText("body").build()
        val old = sbn(notification, 42)
        val repost = sbn(notification, 43)
        assertTrue(NotificationExtraction.removedInstanceStillActive(old, arrayOf(old)))
        assertTrue(!NotificationExtraction.removedInstanceStillActive(old, arrayOf(repost)))
    }

    @Test fun reconnectOrdersActiveNotificationsNewestFirstWithKeyTieBreak() {
        data class Item(val key: String, val postTime: Long)
        val ordered = NotificationExtraction.newestFirst(
            listOf(Item("b", 1L), Item("c", 3L), Item("a", 3L), Item("d", 2L)),
            { it.postTime },
            { it.key },
        )
        assertEquals(listOf("a", "c", "d", "b"), ordered.map { it.key })
    }

    @Test fun applicationMetadataUsesTheInstalledApplicationLabel() {
        assertEquals(
            context.applicationInfo.loadLabel(context.packageManager).toString(),
            NotificationAppMetadata.displayLabel(context.packageManager, context.applicationInfo, context.packageName),
        )
    }

    @Test @Config(shadows = [CountingPackageManager::class])
    fun metadataUsesOnePackageLookupWithoutApplicationFallback() {
        CountingPackageManager.reset(false)
        assertEquals(ResolvedNotificationAppMetadata("Example", null), NotificationAppMetadata.resolve(context.packageManager, "example.counted"))
        assertEquals(1, CountingPackageManager.packageCalls)
        assertEquals(0, CountingPackageManager.applicationCalls)
    }

    @Test @Config(shadows = [CountingPackageManager::class])
    fun metadataFallsBackToApplicationLookupWhenPackageIsMissing() {
        CountingPackageManager.reset(true)
        assertEquals(ResolvedNotificationAppMetadata("Example", null), NotificationAppMetadata.resolve(context.packageManager, "example.counted"))
        assertEquals(1, CountingPackageManager.packageCalls)
        assertEquals(1, CountingPackageManager.applicationCalls)
    }

    @Test @Config(sdk = [26]) fun applicationMetadataResolvesInstalledIconOnApi26() {
        val packageName = "example.notification.app"
        val iconResource = android.R.drawable.btn_star
        shadowOf(context.packageManager).addPackage(PackageInfo().apply {
            this.packageName = packageName
            versionCode = 1
            applicationInfo = ApplicationInfo().apply {
                this.packageName = packageName
                icon = iconResource
                nonLocalizedLabel = "Example"
            }
        })
        shadowOf(context.packageManager).setApplicationIcon(packageName, ColorDrawable(Color.CYAN))
        val metadata = checkNotNull(NotificationAppMetadata.resolve(context.packageManager, packageName))

        assertEquals("Example", metadata.label)
        assertTrue(checkNotNull(metadata.iconPngBase64).isNotBlank())
    }

    @Test fun applicationIconRasterizationProducesBounded32PixelPng() {
        val icon = checkNotNull(NotificationAppMetadata.encodeIcon(ColorDrawable(Color.CYAN)))
        val iconBytes = Base64.decode(icon, Base64.NO_WRAP)
        val bitmap = checkNotNull(BitmapFactory.decodeByteArray(iconBytes, 0, iconBytes.size))
        assertEquals(32, bitmap.width)
        assertEquals(32, bitmap.height)
        assertTrue(Base64.decode(icon, Base64.NO_WRAP).size <= 8192)
    }

    @Test fun missingApplicationMetadataDoesNotDropNotificationContent() {
        val notification = Notification.Builder(context, "test").setContentText("Text").build()
        val captured = checkNotNull(NotificationExtraction.extract(context, sbn(notification)))

        assertNull(captured.appIconPngBase64)
        assertEquals("Text", captured.text)
    }

    @Test fun iconCacheReusesBytesForTheSamePackageVersionAndBoundsOldVersions() {
        val packageName = "test.cache.${System.nanoTime()}"
        assertEquals("first", NotificationAppMetadata.cachedIcon(packageName, 1) { "first" })
        assertEquals("first", NotificationAppMetadata.cachedIcon(packageName, 1) { "second" })
        repeat(64) { version -> NotificationAppMetadata.cachedIcon(packageName, version + 2L) { "version-$version" } }
        assertEquals("replaced", NotificationAppMetadata.cachedIcon(packageName, 1) { "replaced" })
    }

    @Test fun failedIconEncodingIsOmittedRatherThanCachedAsContent() {
        val packageName = "test.failure.${System.nanoTime()}"
        assertNull(NotificationAppMetadata.cachedIcon(packageName, 1) { null })
        assertEquals("available", NotificationAppMetadata.cachedIcon(packageName, 1) { "available" })
    }

    @Test fun missingApplicationLabelUsesThePackageSentinelInsteadOfAGenericTerminalSegment() {
        assertEquals("com.openchamber.app", NotificationAppMetadata.fallbackLabel("com.openchamber.app"))
        assertEquals("android", NotificationAppMetadata.fallbackLabel("android"))
    }
}

@Implements(className = "android.app.ApplicationPackageManager", isInAndroidSdk = false)
class CountingPackageManager : ShadowApplicationPackageManager() {
    companion object {
        var packageCalls = 0
        var applicationCalls = 0
        var missing = false
        fun reset(packageMissing: Boolean) {
            packageCalls = 0
            applicationCalls = 0
            missing = packageMissing
        }
        fun info() = ApplicationInfo().apply { packageName = "example.counted"; nonLocalizedLabel = "Example" }
    }

    @Implementation
    override fun getPackageInfo(packageName: String, flags: Int): PackageInfo {
        packageCalls++
        if (missing) throw PackageManager.NameNotFoundException(packageName)
        return PackageInfo().apply { applicationInfo = info() }
    }

    @Implementation
    override fun getApplicationInfo(packageName: String, flags: Int): ApplicationInfo {
        applicationCalls++
        return info()
    }

    @Implementation
    override fun getApplicationIcon(packageName: String): android.graphics.drawable.Drawable {
        throw PackageManager.NameNotFoundException(packageName)
    }
}
