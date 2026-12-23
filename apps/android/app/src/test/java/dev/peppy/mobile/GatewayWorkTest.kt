package dev.peppy.mobile

import android.content.Context
import androidx.lifecycle.LiveData
import androidx.test.core.app.ApplicationProvider
import androidx.work.Configuration
import androidx.work.Operation
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.WorkManagerTestInitHelper
import com.google.common.util.concurrent.SettableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class GatewayWorkTest {
    @Test fun drainingCapabilitiesStayLazyUntilBootstrapFinishes() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        val state = dev.peppy.mobile.gateway.GatewayStateStore(context)
        state.startBootstrap()
        state.advance(dev.peppy.mobile.gateway.SyncPhase.BOOTSTRAP_DRAINING)
        var remaining = true
        var elapsed = 0L
        val client = java.lang.reflect.Proxy.newProxyInstance(
            uniffi.peppy_mobile_bindings.NativeClientInterface::class.java.classLoader,
            arrayOf(uniffi.peppy_mobile_bindings.NativeClientInterface::class.java),
        ) { _, method, _ ->
            check(method.name == "applyPending" || method.name.startsWith("applyPending-")) { method.name }
            if (remaining) elapsed = GatewaySync.SNAPSHOT_DRAIN_BUDGET_MS + 1
            uniffi.peppy_mobile_bindings.NativeApplyReport(0uL, 0uL, 0uL, 0uL, if (remaining) 1uL else 0uL, 0uL)
        } as uniffi.peppy_mobile_bindings.NativeClientInterface
        var calls = 0
        val supplied = org.json.JSONObject("""{"capabilities":{"setup":{"state":"original"}}}""")
        LoopbackHttpServer { LoopbackHttpServer.Response(204) }.use { server ->
            val sync = GatewaySync(
                SyncTransport(client, dev.peppy.mobile.gateway.GatewayHttp(server.origin, "token"), state, "device",
                    org.json.JSONObject(), { calls++; supplied }),
                SyncEffectRunners(
                    { dev.peppy.mobile.sms.DispatchSummary(0, 0, 0, false) },
                    { dev.peppy.mobile.mms.MmsTransferResult(false, 0, 0, emptyList()) },
                    { false }, { false }, {}, {}, { false }, { false }, {}, {}, { false },
                ),
                SyncCallbacks({ true }, { commit -> commit(); true }, { true }, { 0L }, { elapsed }),
            )
            val capabilities = GatewaySync::class.java.getDeclaredMethod("capabilitiesForPhase").apply { isAccessible = true }
            val finish = GatewaySync::class.java.getDeclaredMethod("finishBootstrap").apply { isAccessible = true }
            capabilities.invoke(sync)
            assertEquals(true, finish.invoke(sync))
            assertEquals(0, calls)
            assertEquals(dev.peppy.mobile.gateway.SyncPhase.BOOTSTRAP_DRAINING, state.phase)
            remaining = false
            elapsed = 0L
            assertEquals(false, finish.invoke(sync))
            assertEquals(dev.peppy.mobile.gateway.SyncPhase.LIVE, state.phase)
            assertEquals(1, calls)
            assertEquals("original", supplied.getJSONObject("capabilities").getJSONObject("setup").getString("state"))
        }
    }

    @Test fun callbackReplayReopensAfterSmsRetiresClient() {
        class Client(var retired: Boolean = false)
        val first = Client()
        val replacement = Client()
        var current = first
        var opens = 0
        var mmsReplayed = false
        replaySmsAndMmsCallbacks(
            openClient = { opens++; current },
            replaySms = { it.retired = true; current = replacement },
            replayMms = { check(!it.retired); mmsReplayed = it === replacement },
        )
        assertEquals(2, opens)
        assertTrue(mmsReplayed)
    }

    @Test fun failedPeriodicRegistrationRetriesAndNewManagerRegisters() {
        val context = testContext()
        val first = WorkManager.getInstance(context)
        var builds = 0
        val registration = PeriodicWorkRegistration("registration-retry-test") {
            builds++
            if (builds == 1) throw IllegalStateException("request failed")
            androidx.work.PeriodicWorkRequestBuilder<MmsCaptureWorker>(15, java.util.concurrent.TimeUnit.MINUTES).build()
        }
        try {
            registration.ensure(first)
            fail("expected request failure")
        } catch (_: IllegalStateException) {}
        registration.ensure(first)
        assertEquals(2, builds)
        assertEquals(1, first.getWorkInfosForUniqueWork("registration-retry-test").get().size)
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        val second = WorkManager.getInstance(context)
        assertNotSame(first, second)
        registration.ensure(second)
        assertEquals(3, builds)
        assertEquals(1, second.getWorkInfosForUniqueWork("registration-retry-test").get().size)
    }

    @Test fun capturePeriodicRegistrationIsDeduplicatedForCurrentWorkManager() {
        val context = testContext()
        val manager = WorkManager.getInstance(context)
        MmsCaptureWork.ensurePeriodic(context)
        SmsCaptureWork.ensurePeriodic(context)
        manager.cancelUniqueWork(MmsCaptureWork.PERIODIC_NAME).result.get()
        manager.cancelUniqueWork(SmsCaptureWork.PERIODIC_NAME).result.get()
        MmsCaptureWork.ensurePeriodic(context)
        SmsCaptureWork.ensurePeriodic(context)
        assertEquals(1, manager.getWorkInfosForUniqueWork(MmsCaptureWork.PERIODIC_NAME).get().size)
        assertEquals(1, manager.getWorkInfosForUniqueWork(SmsCaptureWork.PERIODIC_NAME).get().size)
        assertEquals(androidx.work.WorkInfo.State.CANCELLED, manager.getWorkInfosForUniqueWork(MmsCaptureWork.PERIODIC_NAME).get().single().state)
        assertEquals(androidx.work.WorkInfo.State.CANCELLED, manager.getWorkInfosForUniqueWork(SmsCaptureWork.PERIODIC_NAME).get().single().state)
    }

    @Test fun productionCoalescerAppendsOnlyOneSuccessorForAnActivePass() {
        val coalescer = GatewaySyncCoalescer()
        coalescer.begin()

        assertTrue(coalescer.request())
        assertFalse(coalescer.request())

        // A wake after a new pass begins must append one successor rather than be lost to KEEP.
        val restarted = GatewaySyncCoalescer().apply { begin() }
        assertTrue(restarted.request())
        assertFalse(restarted.request())
    }

    @Test fun normalEnqueueCoalescesHintsBeforeAPassStarts() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )

        GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)
        GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)

        assertEquals(1, WorkManager.getInstance(context).getWorkInfosForUniqueWork(GatewayWork.NAME).get().size)
    }

    @Test fun captureFollowupDoesNotRequestAnotherCapturePass() {
        val context = testContext()
        GatewayWork.beginPass(context)

        GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.SMS_CAPTURE)

        assertFalse(GatewayWork.beginPass(context))
    }

    @Test fun smsAndMmsCaptureFollowupsNotifyLocalCaptureListener() {
        val context = testContext()
        var notifications = 0
        val previous = RcsSendWake.localCaptureListener
        RcsSendWake.localCaptureListener = { notifications += 1 }
        try {
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.SMS_CAPTURE)
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.MMS_CAPTURE)
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.RCS_RECEIVE)
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.HISTORY_CONTROL)
            assertEquals(2, notifications)
        } finally {
            RcsSendWake.localCaptureListener = previous
        }
    }

    @Test fun ordinaryAndUrgentEnqueuesRequestCapture() {
        val context = testContext()

        GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)
        assertTrue(GatewayWork.beginPass(context))
        GatewayWork.enqueueUrgent(context, GatewayEnqueueCause.RELAY_WAKE)

        assertTrue(GatewayWork.beginPass(context))
    }

    @Test fun captureHintIsClearedAfterAPass() {
        val context = testContext()

        GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)

        assertTrue(GatewayWork.beginPass(context))
        assertFalse(GatewayWork.beginPass(context))
    }

    @Test fun deferredProducerPassRestoresConsumedCaptureHint() {
        val context = testContext()
        GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)
        assertTrue(GatewayWork.beginPass(context))

        GatewayWork.restoreCaptureHint(context)

        assertTrue(GatewayWork.beginPass(context))
    }

    @Test fun missingCaptureHintConservativelyRequestsCapture() {
        val context = testContext()

        assertTrue(GatewayWork.beginPass(context))
    }

    @Test fun smsCaptureRequiresHintAndReadPermission() {
        assertTrue(GatewayWork.shouldEnqueueSmsCapture(captureHint = true, readGranted = true))
        assertFalse(GatewayWork.shouldEnqueueSmsCapture(captureHint = true, readGranted = false))
        assertFalse(GatewayWork.shouldEnqueueSmsCapture(captureHint = false, readGranted = true))
        assertFalse(GatewayWork.shouldEnqueueSmsCapture(captureHint = false, readGranted = false))
    }

    @Test fun mmsCaptureRequiresHintEnablementAndReceivePermission() {
        assertTrue(GatewayWork.shouldEnqueueMmsCapture(captureHint = true, enabled = true, receiveGranted = true))
        assertFalse(GatewayWork.shouldEnqueueMmsCapture(captureHint = true, enabled = true, receiveGranted = false))
        assertFalse(GatewayWork.shouldEnqueueMmsCapture(captureHint = true, enabled = false, receiveGranted = true))
        assertFalse(GatewayWork.shouldEnqueueMmsCapture(captureHint = false, enabled = true, receiveGranted = true))
    }

    @Test fun urgentWorkUsesExpeditedFallbackOnlyOnSupportedAndroidVersions() {
        assertFalse(GatewayWork.createRequest(urgent = true, apiLevel = 30).workSpec.expedited)
        val urgent = GatewayWork.createRequest(urgent = true, apiLevel = 31).workSpec
        val normal = GatewayWork.createRequest(urgent = false, apiLevel = 31).workSpec
        assertTrue(urgent.expedited)
        assertEquals(0L, urgent.initialDelay)
        assertEquals(0L, normal.initialDelay)
    }

    @Test fun enqueueRecordsTheCauseForEachEntryPoint() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add) {
            val context = testContext()
            GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS)
            GatewayWork.enqueueUrgent(context, GatewayEnqueueCause.RELAY_WAKE)
            GatewayWork.enqueueAfterCapture(context, GatewayEnqueueCause.SMS_CAPTURE)
        }

        val causes = events.map(::traceFields)
            .filter { it["event"] == SyncTraceEvent.GATEWAY_ENQUEUE.code }
            .map { it.getValue(SyncTraceField.REASON.code.toString()) }
        assertEquals(
            listOf(
                GatewayEnqueueCause.SETTINGS.code,
                GatewayEnqueueCause.RELAY_WAKE.code,
                GatewayEnqueueCause.SMS_CAPTURE.code,
            ),
            causes,
        )
    }

    @Test fun rcsBootstrapCauseIsAppendedWithStableCode() {
        assertEquals(34L, GatewayEnqueueCause.RCS_BOOTSTRAP.code)
        assertEquals(GatewayEnqueueCause.RCS_BOOTSTRAP, GatewayEnqueueCause.entries.last())
        assertEquals(GatewayEnqueueCause.entries.size, GatewayEnqueueCause.entries.map { it.code }.toSet().size)
    }

    @Test fun pendingPeriodicRegistrationDeduplicatesRetriesAsyncFailureAndIgnoresStaleFailure() {
        val context = testContext()
        val first = WorkManager.getInstance(context)
        val enqueues = AtomicInteger()
        val futures = java.util.concurrent.CopyOnWriteArrayList<SettableFuture<Operation.State.SUCCESS>>()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val registration = PeriodicWorkRegistration(
            "pending-registration-test",
            enqueue = { _, _, _, _ ->
                if (enqueues.incrementAndGet() == 1) {
                    entered.countDown()
                    check(release.await(10, TimeUnit.SECONDS)) { "release timed out" }
                }
                val future = SettableFuture.create<Operation.State.SUCCESS>()
                futures += future
                fakeOperation(future)
            },
        ) { PeriodicWorkRequestBuilder<MmsCaptureWorker>(15, TimeUnit.MINUTES).build() }

        // 1. A blocked in-flight enqueue dedupes a concurrent caller and a later caller while pending.
        var blockedFailure: Throwable? = null
        val blocked = Thread {
            try { registration.ensure(first) } catch (t: Throwable) { blockedFailure = t }
        }
        blocked.start()
        try {
            assertTrue(entered.await(10, TimeUnit.SECONDS))
            registration.ensure(first)
            assertEquals(1, enqueues.get())
        } finally {
            release.countDown()
            blocked.join(10_000)
        }
        assertFalse(blocked.isAlive)
        assertNull(blockedFailure)
        registration.ensure(first)
        assertEquals(1, enqueues.get())

        // 2. An async failure clears the claim so the next ensure re-registers.
        futures[0].setException(IllegalStateException("async failure"))
        registration.ensure(first)
        assertEquals(2, enqueues.get())
        val future2 = futures[1]

        // 3. A stale failure from the replaced WorkManager must not clear the current claim.
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        val second = WorkManager.getInstance(context)
        assertNotSame(first, second)
        registration.ensure(second)
        assertEquals(3, enqueues.get())
        future2.setException(IllegalStateException("late old failure"))
        registration.ensure(second)
        assertEquals(3, enqueues.get())

        // 4. A successful async result keeps the registration deduplicated.
        futures[2].set(Operation.SUCCESS)
        registration.ensure(second)
        assertEquals(3, enqueues.get())
    }

    private fun fakeOperation(future: SettableFuture<Operation.State.SUCCESS>): Operation = object : Operation {
        private val state = object : LiveData<Operation.State>() {}
        override fun getState(): LiveData<Operation.State> = state
        override fun getResult(): com.google.common.util.concurrent.ListenableFuture<Operation.State.SUCCESS> = future
    }

    private fun testContext(): Context {
        val context = ApplicationProvider.getApplicationContext<Context>()
        context.getSharedPreferences("peppy-gateway-sync-coalesce", Context.MODE_PRIVATE).edit().clear().commit()
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        return context
    }

    private fun traceFields(line: String): Map<String, Long> = line.split(' ').associate { token ->
        val (key, value) = token.split('=', limit = 2)
        key to value.toLong()
    }
}
