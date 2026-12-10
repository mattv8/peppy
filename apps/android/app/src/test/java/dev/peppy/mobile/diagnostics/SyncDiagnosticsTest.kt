package dev.peppy.mobile.diagnostics

import androidx.work.Configuration
import androidx.work.Data
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.TestListenableWorkerBuilder
import androidx.work.testing.WorkManagerTestInitHelper
import dev.peppy.mobile.GatewaySyncWorker
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.gateway.GatewayHttp
import dev.peppy.mobile.gateway.GatewayHttpRoute
import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.NativeGateway
import java.util.concurrent.CopyOnWriteArrayList
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class SyncDiagnosticsTest : GatewayTestBase() {
    @Test fun scopedSinkRecordsOnlyTheInstallingThread() {
        val events = CopyOnWriteArrayList<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add) {
            Thread { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START, SyncTraceField.COUNT to 2L) }.apply { start(); join() }
            SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START, SyncTraceField.COUNT to 1L)
        }
        assertEquals(1L, traceFields(events.single()).getValue(SyncTraceField.COUNT.code.toString()))
    }

    @Test fun defaultScopedSinkSkipsBackgroundMeasurementsAndTimingSuppliers() {
        val events = CopyOnWriteArrayList<String>()
        val calls = java.util.concurrent.atomic.AtomicLong()
        var workerFailed: Throwable? = null
        SyncDiagnostics.withTestConfiguration(
            enabled = true,
            clock = { calls.incrementAndGet() },
            cpuMs = { calls.incrementAndGet() },
            sink = events::add,
        ) {
            Thread {
                try {
                    assertFalse(SyncDiagnostics.enabled)
                    assertEquals(0L, SyncDiagnostics.nowMs())
                    assertEquals("native", SyncDiagnostics.measureNativeOpen(cold = true) { "native" })
                    assertEquals("measured", SyncDiagnostics.measure(SyncTraceEvent.HTTP_REQUEST) { "measured" })
                    assertEquals("phase", SyncDiagnostics.measurePhase(1L) { "phase" })
                    assertEquals("stage", SyncDiagnostics.measureStage(SyncTraceEvent.CAPTURE_PROGRESS, SyncDiagnosticStage.SMS_LIVE) { "stage" })
                    assertEquals("fields", SyncDiagnostics.measureWithFields(SyncTraceEvent.MMS_CAPTURE_PASS, { calls.incrementAndGet(); emptyArray() }) { "fields" })
                    assertEquals("provider", SyncDiagnostics.measureProvider({ _, _ -> calls.incrementAndGet() }) { "provider" })
                } catch (error: Throwable) {
                    workerFailed = error
                }
            }.apply { start(); join() }
        }
        assertNull(workerFailed)
        assertEquals(0L, calls.get())
        assertTrue(events.isEmpty())
    }

    @Test fun unscopedSinkRecordsBackgroundThread() {
        val events = CopyOnWriteArrayList<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add, recordingThread = null) {
            Thread { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START) }.apply { start(); join() }
        }
        val event = events.map(::traceFields).single { it["event"] == SyncTraceEvent.GATEWAY_START.code }
        assertEquals(SyncTraceEvent.GATEWAY_START.code, event.getValue("event"))
    }

    @Test fun nestedScopedConfigurationRestoresOuterSinkAfterFailure() {
        val events = CopyOnWriteArrayList<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add, recordingThread = null) {
            try {
                SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, { error("inner sink") }, recordingThread = Thread.currentThread()) {
                    throw IllegalStateException("expected")
                }
            } catch (_: IllegalStateException) {
            }
            Thread { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START) }.apply { start(); join() }
        }
        val event = events.map(::traceFields).single { it["event"] == SyncTraceEvent.GATEWAY_START.code }
        assertEquals(SyncTraceEvent.GATEWAY_START.code, event.getValue("event"))
    }

    @Test fun disabledDiagnosticsDoNotInvokeTheSinkOrSetATrace() {
        var sinkCalled = false
        SyncDiagnostics.withTestConfiguration(false, { 1L }, { 1L }, { sinkCalled = true }) {
            SyncDiagnostics.withTrace(7) { SyncDiagnostics.record(SyncTraceEvent.GATEWAY_START) }
            assertEquals(0L, SyncDiagnostics.currentTraceId())
        }
        assertFalse(sinkCalled)
    }

    @Test fun sinkFailureDoesNotChangeMeasuredResult() {
        var time = 10L
        val result = SyncDiagnostics.withTestConfiguration(true, { time++ }, { 2L }, { error("sink") }) {
            SyncDiagnostics.measure(SyncTraceEvent.GATEWAY_PHASE) { "unchanged" }
        }
        assertEquals("unchanged", result)
    }

    @Test fun measureRecordsDurationAndCpuAndRethrowsOriginalFailure() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, listOf(10L, 40L, 100L).iterator()::next, listOf(3L, 11L).iterator()::next, events::add, recordingThread = Thread.currentThread()) {
            val failure = IllegalStateException("original")
            try {
                SyncDiagnostics.measure(SyncTraceEvent.HTTP_REQUEST) { throw failure }
                fail("expected original failure")
            } catch (caught: IllegalStateException) {
                assertTrue(caught === failure)
            }
        }
        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.HTTP_REQUEST.code, event.getValue("event"))
        assertEquals(30L, event.getValue(SyncTraceField.DURATION_MS.code.toString()))
        assertEquals(8L, event.getValue(SyncTraceField.CPU_MS.code.toString()))
        assertEquals(0L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun nestedTraceRestoresTheOuterTrace() {
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, {}) {
            SyncDiagnostics.withTrace(3L) {
                SyncDiagnostics.withTrace(4L) { assertEquals(4L, SyncDiagnostics.currentTraceId()) }
                assertEquals(3L, SyncDiagnostics.currentTraceId())
            }
            assertEquals(0L, SyncDiagnostics.currentTraceId())
        }
    }

    @Test fun routeCategoryDoesNotExposeDynamicOrSecretPathSegments() {
        assertEquals(GatewayHttpRoute.ATTACHMENTS, GatewayHttp.routeCategory("/v1/attachments/token-should-not-appear?secret=abc"))
        assertEquals(GatewayHttpRoute.OTHER, GatewayHttp.routeCategory("/v1/unknown/password=secret"))
        assertTrue(GatewayHttp.routeCategory("/v1/events?after=123") == GatewayHttpRoute.EVENTS)
    }

    @Test fun nativeOpenNullIsUnchangedAndRecordedAsFailure() {
        context.getSharedPreferences("peppy-secure", 0).edit().clear().commit()
        NativeGateway.closeForTest()
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, listOf(10L, 30L, 40L).iterator()::next, listOf(2L, 7L).iterator()::next, events::add, recordingThread = Thread.currentThread()) {
            assertNull(NativeGateway.open(context))
        }
        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.NATIVE_OPEN.code, event.getValue("event"))
        assertEquals(1L, event.getValue(SyncTraceField.COLD.code.toString()))
        assertEquals(20L, event.getValue(SyncTraceField.DURATION_MS.code.toString()))
        assertEquals(5L, event.getValue(SyncTraceField.CPU_MS.code.toString()))
        assertEquals(0L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun nativeMeasurementRethrowsTheOriginalFailureWithExactDeltas() {
        val events = mutableListOf<String>()
        val failure = IllegalStateException("native failure")
        SyncDiagnostics.withTestConfiguration(true, listOf(20L, 50L, 80L).iterator()::next, listOf(4L, 13L).iterator()::next, events::add, recordingThread = Thread.currentThread()) {
            try {
                SyncDiagnostics.measureNativeOpen(cold = false) { throw failure }
                fail("expected native failure")
            } catch (caught: IllegalStateException) {
                assertTrue(caught === failure)
            }
        }
        val event = traceFields(events.single())
        assertEquals(30L, event.getValue(SyncTraceField.DURATION_MS.code.toString()))
        assertEquals(9L, event.getValue(SyncTraceField.CPU_MS.code.toString()))
        assertEquals(0L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun cachedNativeOpenDoesNotRecordButColdAndFailedOpensDo() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            assertEquals("cached", SyncDiagnostics.measureNativeOpen(cold = false) { "cached" })
            assertEquals("cold", SyncDiagnostics.measureNativeOpen(cold = true) { "cold" })
            assertNull(SyncDiagnostics.measureNativeOpen(cold = false, succeeded = { it != null }) { null })
            try {
                SyncDiagnostics.measureNativeOpen(cold = false) { throw IllegalStateException("failed") }
            } catch (_: IllegalStateException) {
            }
        }

        assertEquals(3, events.size)
        assertEquals(1L, traceFields(events[0]).getValue(SyncTraceField.COLD.code.toString()))
        assertEquals(1L, traceFields(events[0]).getValue(SyncTraceField.SUCCESS.code.toString()))
        assertEquals(0L, traceFields(events[1]).getValue(SyncTraceField.COLD.code.toString()))
        assertEquals(0L, traceFields(events[1]).getValue(SyncTraceField.SUCCESS.code.toString()))
        assertEquals(0L, traceFields(events[2]).getValue(SyncTraceField.COLD.code.toString()))
        assertEquals(0L, traceFields(events[2]).getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun disabledMeasurementMethodsDoNotInvokeSuppliers() {
        val calls = java.util.concurrent.atomic.AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            assertEquals("result", SyncDiagnostics.measure(SyncTraceEvent.HTTP_REQUEST) { "result" })
            assertEquals("phase", SyncDiagnostics.measurePhase(1L) { "phase" })
            assertEquals("native", SyncDiagnostics.measureNativeOpen(cold = true) { "native" })
        }
        assertEquals(0L, calls.get())
    }

    @Test fun measureStageUsesInjectedClockCpuAndRecordsTheStage() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, listOf(10L, 40L, 100L).iterator()::next, listOf(3L, 11L).iterator()::next, events::add, recordingThread = Thread.currentThread()) {
            assertEquals("result", SyncDiagnostics.measureStage(SyncTraceEvent.CAPTURE_PROGRESS, SyncDiagnosticStage.SMS_LIVE) { "result" })
        }

        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.CAPTURE_PROGRESS.code, event.getValue("event"))
        assertEquals(SyncDiagnosticStage.SMS_LIVE, event.getValue(SyncTraceField.STAGE.code.toString()))
        assertEquals(30L, event.getValue(SyncTraceField.DURATION_MS.code.toString()))
        assertEquals(8L, event.getValue(SyncTraceField.CPU_MS.code.toString()))
        assertEquals(1L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun measureStageDoesNotTurnMeasurementFailureIntoABlockFailure() {
        SyncDiagnostics.withTestConfiguration(true, { error("clock") }, { error("cpu") }, { error("sink") }) {
            assertEquals("result", SyncDiagnostics.measureStage(SyncTraceEvent.CAPTURE_PROGRESS, SyncDiagnosticStage.SMS_LIVE) { "result" })
        }
    }

    @Test fun providerMeasurementAccumulatesInjectedTimingWithoutChangingResults() {
        var duration = -1L
        var cpu = -1L
        SyncDiagnostics.withTestConfiguration(true, listOf(10L, 40L).iterator()::next, listOf(3L, 11L).iterator()::next, { error("sink") }) {
            assertEquals("result", SyncDiagnostics.measureProvider({ elapsed, threadCpu -> duration = elapsed; cpu = threadCpu }) { "result" })
        }

        assertEquals(30L, duration)
        assertEquals(8L, cpu)

        SyncDiagnostics.withTestConfiguration(true, { error("clock") }, { error("cpu") }, { error("sink") }) {
            assertEquals("unchanged", SyncDiagnostics.measureProvider({ _, _ -> error("callback") }) { "unchanged" })
        }
    }

    @Test fun providerMeasurementRethrowsTheOriginalFailureWhenTimingOrCallbackFails() {
        val failure = IllegalStateException("original")
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, { error("sink") }) {
            try {
                SyncDiagnostics.measureProvider({ _, _ -> error("callback") }) { throw failure }
                fail("expected original failure")
            } catch (caught: IllegalStateException) {
                assertTrue(caught === failure)
            }
        }
    }

    @Test fun mmsPassMeasurementRecordsThreadCpuAndPreservesTheOriginalFailure() {
        val events = mutableListOf<String>()
        val failure = IllegalStateException("original")

        SyncDiagnostics.withTestConfiguration(true, listOf(10L, 40L, 50L).iterator()::next, listOf(3L, 11L).iterator()::next, events::add, recordingThread = Thread.currentThread()) {
            try {
                SyncDiagnostics.measureWithFields(SyncTraceEvent.MMS_CAPTURE_PASS, { arrayOf(SyncTraceField.ROWS to 2L) }) {
                    throw failure
                }
                fail("expected original failure")
            } catch (caught: IllegalStateException) {
                assertTrue(caught === failure)
            }
        }

        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.MMS_CAPTURE_PASS.code, event.getValue("event"))
        assertEquals(30L, event.getValue(SyncTraceField.DURATION_MS.code.toString()))
        assertEquals(8L, event.getValue(SyncTraceField.CPU_MS.code.toString()))
        assertEquals(0L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
        assertEquals(2L, event.getValue(SyncTraceField.ROWS.code.toString()))
    }

    @Test fun phoneReadPassEmitsNumericOutcomeAndProviderCounters() {
        val events = mutableListOf<String>()
        val counters = PhoneReadDiagnostics.Counters().apply {
            providerQueries = 2
            rowsRead = 7
            providerDurationMs = 11
        }

        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            PhoneReadDiagnostics.pass(PhoneReadDiagnostics.ACTED, counters)
        }

        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.PHONE_READ_PASS.code, event.getValue("event"))
        assertEquals(PhoneReadDiagnostics.ACTED, event.getValue(SyncTraceField.OUTCOME.code.toString()))
        assertEquals(2L, event.getValue(SyncTraceField.PROVIDER_READS.code.toString()))
        assertEquals(7L, event.getValue(SyncTraceField.ROWS.code.toString()))
        assertEquals(11L, event.getValue(SyncTraceField.PROVIDER_DURATION_MS.code.toString()))
    }

    @Test fun carrierDispatchRecordsCountsAndNonzeroWaitReasonsOnlyWhenEnabled() {
        val events = mutableListOf<String>()
        fun record(enabled: Boolean) = SyncDiagnostics.withTestConfiguration(enabled, { 1L }, { 1L }, events::add) {
            BackgroundDiagnostics.carrierDispatch(1, 2, 3, 4, intArrayOf(0, 4, 0))
        }
        record(false)
        assertTrue(events.isEmpty())
        record(true)
        assertEquals(2, events.size)
        assertEquals(SyncTraceEvent.CARRIER_DISPATCH.code, traceFields(events[0]).getValue("event"))
        assertEquals(1L, traceFields(events[0]).getValue(SyncTraceField.TRANSPORT.code.toString()))
        assertEquals(2L, traceFields(events[0]).getValue(SyncTraceField.SUBMITTED.code.toString()))
        assertEquals(3L, traceFields(events[0]).getValue(SyncTraceField.REFUSED.code.toString()))
        assertEquals(4L, traceFields(events[0]).getValue(SyncTraceField.WAITING.code.toString()))
        assertEquals(SyncTraceEvent.CARRIER_DISPATCH_WAIT.code, traceFields(events[1]).getValue("event"))
        assertEquals(4L, traceFields(events[1]).getValue(SyncTraceField.COUNT.code.toString()))
    }

    @Test fun everyPermitStateHasADistinctCarrierWaitReason() {
        val reasons = uniffi.peppy_mobile_bindings.NativePermitState.entries.map(CarrierWaitReason::permit)
        assertEquals(reasons.size, reasons.toSet().size)
        assertTrue(reasons.all { it in 1 until CarrierWaitReason.SIZE })
    }

    @Test fun gatewayWorkerRetainsSameSessionDiagnosticMetadataAndMeasuresQueueDelay() {
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        val input = SyncDiagnostics.withTestConfiguration(true, { 0L }, { 0L }, {}, sessionToken = 1L) {
            GatewayWork.createRequest(
                urgent = false,
                diagnosticParent = 71L,
                enqueuedMs = 0L,
                requestTrace = 72L,
                session = 1L,
            ).workSpec.input
        }
        val events = CopyOnWriteArrayList<String>()

        SyncDiagnostics.withTestConfiguration(true, { 100L }, { 1L }, events::add, sessionToken = 1L, recordingThread = null) {
            assertEquals(androidx.work.ListenableWorker.Result.success(), gatewayWorker(input).startWork().get())
        }

        val start = events.map(::traceFields).single { it["event"] == SyncTraceEvent.GATEWAY_START.code }
        assertEquals(100L, start.getValue(SyncTraceField.DELAY_MS.code.toString()))
        assertEquals(71L, start.getValue(SyncTraceField.PARENT_ID.code.toString()))
        assertEquals(72L, start.getValue(SyncTraceField.TRACE_ID.code.toString()))
        assertFalse(start.containsKey(SyncTraceField.UNAVAILABLE.code.toString()))
    }

    @Test fun gatewayWorkerRejectsMismatchedAndMissingDiagnosticMetadata() {
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        val mismatched = SyncDiagnostics.withTestConfiguration(true, { 0L }, { 0L }, {}, sessionToken = 1L) {
            GatewayWork.createRequest(
                urgent = false,
                diagnosticParent = 71L,
                enqueuedMs = 0L,
                requestTrace = 72L,
                session = SyncDiagnostics.currentSessionToken(),
            ).workSpec.input
        }
        val events = CopyOnWriteArrayList<String>()
        SyncDiagnostics.withTestConfiguration(true, { 100L }, { 1L }, events::add, sessionToken = 2L, recordingThread = null) {
            assertEquals(androidx.work.ListenableWorker.Result.success(), gatewayWorker(mismatched).startWork().get())
            assertEquals(androidx.work.ListenableWorker.Result.success(), gatewayWorker(Data.EMPTY).startWork().get())
        }
        val starts = events.map(::traceFields).filter { it["event"] == SyncTraceEvent.GATEWAY_START.code }
        assertEquals(2, starts.size)
        starts.forEach { start ->
            assertEquals(1L, start.getValue(SyncTraceField.UNAVAILABLE.code.toString()))
            assertFalse(start.containsKey(SyncTraceField.DELAY_MS.code.toString()))
            assertEquals(0L, start.getValue(SyncTraceField.PARENT_ID.code.toString()))
            assertEquals(0L, start.getValue(SyncTraceField.TRACE_ID.code.toString()))
        }
    }

    @Test fun failedGatewayPhaseRecordsStableErrorKindAndRethrowsTheOriginalFailure() {
        val events = mutableListOf<String>()
        val failure = IllegalStateException("original")
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            try {
                SyncDiagnostics.measurePhase(4L, { 3L }) { throw failure }
                fail("expected original failure")
            } catch (caught: IllegalStateException) {
                assertTrue(caught === failure)
            }
        }
        val event = traceFields(events.single())
        assertEquals(SyncTraceEvent.GATEWAY_PHASE.code, event.getValue("event"))
        assertEquals(4L, event.getValue(SyncTraceField.PHASE.code.toString()))
        assertEquals(0L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
        assertEquals(3L, event.getValue(SyncTraceField.CORE_ERROR.code.toString()))
    }

    @Test fun successfulGatewayPhaseOmitsErrorKind() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            assertEquals("ok", SyncDiagnostics.measurePhase(4L, { 3L }) { "ok" })
        }
        val event = traceFields(events.single())
        assertEquals(1L, event.getValue(SyncTraceField.SUCCESS.code.toString()))
        assertFalse(event.containsKey(SyncTraceField.CORE_ERROR.code.toString()))
    }

    private fun gatewayWorker(input: Data) = TestListenableWorkerBuilder<GatewaySyncWorker>(context).setInputData(input).build()

    private fun traceFields(line: String): Map<String, Long> = line.split(' ').associate { token ->
        val (key, value) = token.split('=', limit = 2)
        key to value.toLong()
    }
}
