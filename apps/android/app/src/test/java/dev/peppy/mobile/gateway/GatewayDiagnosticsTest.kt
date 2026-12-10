package dev.peppy.mobile.gateway

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import androidx.work.Configuration
import androidx.work.WorkManager
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.WorkManagerTestInitHelper
import dev.peppy.mobile.GatewayWork
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.LoopbackHttpServer
import dev.peppy.mobile.RemoteMessagingStatus
import dev.peppy.mobile.contacts.ContactPassReport
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import java.io.IOException
import java.util.concurrent.atomic.AtomicLong
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class GatewayDiagnosticsTest {
    @Test fun cleanupReportsOnlyBoundedNumericCountsAndHonorsDiagnosticsOptOut() {
        val traces = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, traces::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.mmsCleanup(3, 2, 1)
        }
        assertEquals(1, traces.size)
        val fields = traces.single().split(' ').associate { token -> token.substringBefore('=') to token.substringAfter('=') }
        assertEquals("20", fields[SyncTraceField.PHASE.code.toString()])
        assertEquals("3", fields[SyncTraceField.COUNT.code.toString()])
        assertEquals("2", fields[SyncTraceField.PROCESSED.code.toString()])
        assertEquals("1", fields[SyncTraceField.PENDING.code.toString()])
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, traces::add) {
            BackgroundDiagnostics.mmsCleanup(3, 2, 1)
        }
        assertEquals(0L, calls.get())
        assertEquals(1, traces.size)
    }

    @Test fun rcsSweepRecordsOnlyBoundedNumericCounts() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.rcsSweep(considered = 9, skipped = 4, complete = 3, incomplete = 1, aborted = 1, pages = 12, durationMs = 77)
        }

        val fields = traceFields(events.single())
        assertEquals(SyncTraceEvent.RCS_SWEEP.code, fields.getValue("event"))
        assertEquals(9L, fields.getValue(SyncTraceField.ROWS.code.toString()))
        assertEquals(4L, fields.getValue(SyncTraceField.COUNT.code.toString()))
        assertEquals(3L, fields.getValue(SyncTraceField.PROCESSED.code.toString()))
        assertEquals(1L, fields.getValue(SyncTraceField.PENDING.code.toString()))
        assertEquals(1L, fields.getValue(SyncTraceField.UNAVAILABLE.code.toString()))
        assertEquals(12L, fields.getValue(SyncTraceField.PAGE_QUERIES.code.toString()))
        assertEquals(77L, fields.getValue(SyncTraceField.DURATION_MS.code.toString()))
    }

    @Test fun rcsSweepKeepsTodaysRecordShapeUntilRpcEntryIsNonZero() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.rcsSweep(considered = 9, skipped = 4, complete = 3, incomplete = 1, aborted = 1, pages = 12, durationMs = 77)
            BackgroundDiagnostics.rcsSweep(considered = 9, skipped = 4, complete = 3, incomplete = 1, aborted = 1, pages = 12, durationMs = 77, rpcEntered = 5)
        }

        assertEquals("event=28 session=1 timestamp_ms=10 trace=0 18=9 19=4 30=3 11=1 12=1 42=12 6=77", events[0])
        assertEquals("event=28 session=1 timestamp_ms=10 trace=0 18=9 19=4 30=3 11=1 12=1 42=12 6=77 92=5", events[1])
    }

    @Test fun contactKeepsTodaysRecordShapeUntilProviderSplitIsNonZero() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.contact(false, ContactPassReport(ContactPassReport.Outcome.PARTIAL, more = true))
            BackgroundDiagnostics.contact(full = true, report = ContactPassReport(ContactPassReport.Outcome.COMPLETED), providerReads = 7, providerDurationMs = 11L)
        }

        assertEquals("event=21 session=1 timestamp_ms=10 trace=0 36=8 18=0 10=0 30=0 14=1 8=0", events[0])
        assertEquals("event=21 session=1 timestamp_ms=10 trace=0 36=7 18=0 10=0 30=0 14=0 8=1 40=7 43=11", events[1])
    }

    @Test fun linkReadinessRecordsTriggerIndexOutcomeDurationAndSuccess() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.linkReadiness(trigger = 1L, indexOutcome = 3L, durationMs = 25L, success = true)
            BackgroundDiagnostics.linkReadiness(trigger = 2L, indexOutcome = 0L, durationMs = 5L, success = false)
        }

        assertEquals("event=34 session=1 timestamp_ms=10 trace=0 93=1 94=3 6=25 8=1", events[0])
        assertEquals("event=34 session=1 timestamp_ms=10 trace=0 93=2 94=0 6=5 8=0", events[1])
    }

    @Test fun disabledLinkReadinessAndSweepDoNotReadSuppliers() {
        // SyncDiagnostics swallows exceptions from its suppliers and sink, so a throwing fake would prove nothing; count calls instead.
        val clockReads = AtomicLong()
        val cpuReads = AtomicLong()
        val sinkCalls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { clockReads.incrementAndGet() }, { cpuReads.incrementAndGet() }, { sinkCalls.incrementAndGet() }) {
            BackgroundDiagnostics.rcsSweep(considered = 1, skipped = 0, complete = 0, incomplete = 0, aborted = 0, pages = 1, durationMs = 1L, rpcEntered = 1)
            BackgroundDiagnostics.linkReadiness(trigger = 1L, indexOutcome = 1L, durationMs = 1L, success = true)
            BackgroundDiagnostics.contact(false, ContactPassReport(ContactPassReport.Outcome.PARTIAL), providerReads = 1, providerDurationMs = 1L)
        }
        assertEquals(0L, clockReads.get())
        assertEquals(0L, cpuReads.get())
        assertEquals(0L, sinkCalls.get())
    }
    @Test fun diagnosticsRequestCarriesParentOnlyWhenEnabled() {
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, {}) {
            assertEquals(42L, GatewayWork.createRequest(false, diagnosticParent = 42L).workSpec.input.getLong(GatewayWork.DIAGNOSTIC_PARENT, 0L))
        }
    }

    @Test fun disabledRequestDoesNotContainDiagnosticInput() {
        SyncDiagnostics.withTestConfiguration(false, { 1L }, { 1L }, {}) {
            assertEquals(-1L, GatewayWork.createRequest(false, diagnosticParent = 42L).workSpec.input.getLong(GatewayWork.DIAGNOSTIC_PARENT, -1L))
        }
    }

    @Test fun loopbackHttpRecordsOnlyCategorizedSuccessAndErrorFields() {
        val events = mutableListOf<String>()
        LoopbackHttpServer { request ->
            when (request.target) {
                "/v1/events?after=7&limit=50" -> LoopbackHttpServer.Response(200, "[]")
                else -> LoopbackHttpServer.Response(409, "bad")
            }
        }.use { server ->
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
                val http = GatewayHttp(server.origin, "secret-token")
                assertEquals(200, http.get("/v1/events?after=7&limit=50").code)
                assertEquals(409, http.postJson("/v1/attachments/private", "abc").code)
            }
        }
        val success = traceFields(events[0])
        val conflict = traceFields(events[1])
        assertEquals(SyncTraceEvent.HTTP_REQUEST.code, success.getValue("event"))
        assertEquals(GatewayHttpMethod.GET.code, success.getValue(SyncTraceField.METHOD.code.toString()))
        assertEquals(GatewayHttpRoute.EVENTS.code, success.getValue(SyncTraceField.ROUTE.code.toString()))
        assertEquals(200L, success.getValue(SyncTraceField.STATUS.code.toString()))
        assertEquals(0L, success.getValue(SyncTraceField.REQUEST_BYTES.code.toString()))
        assertEquals(2L, success.getValue(SyncTraceField.RESPONSE_BYTES.code.toString()))
        assertEquals(1L, success.getValue(SyncTraceField.SUCCESS.code.toString()))
        assertEquals(GatewayHttpMethod.POST.code, conflict.getValue(SyncTraceField.METHOD.code.toString()))
        assertEquals(GatewayHttpRoute.ATTACHMENTS.code, conflict.getValue(SyncTraceField.ROUTE.code.toString()))
        assertEquals(409L, conflict.getValue(SyncTraceField.STATUS.code.toString()))
        assertEquals(3L, conflict.getValue(SyncTraceField.REQUEST_BYTES.code.toString()))
        assertEquals(3L, conflict.getValue(SyncTraceField.RESPONSE_BYTES.code.toString()))
        assertTrue(events.none { it.contains("secret-token") || it.contains("private") || it.contains("after=7") })
    }

    @Test fun closedLoopbackTransportPreservesIOExceptionAndRecordsOneFailure() {
        val events = mutableListOf<String>()
        val server = LoopbackHttpServer { LoopbackHttpServer.Response(200, "[]") }
        val origin = server.origin
        server.close()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            try {
                GatewayHttp(origin, "token").get("/v1/events")
                fail("expected closed loopback transport failure")
            } catch (error: IOException) {
                assertFalse(error is GatewayTransportException)
            }
        }
        assertEquals(1, events.size)
        val failure = traceFields(events.single())
        assertEquals(SyncTraceEvent.HTTP_REQUEST.code, failure.getValue("event"))
        assertEquals(-1L, failure.getValue(SyncTraceField.STATUS.code.toString()))
        assertEquals(0L, failure.getValue(SyncTraceField.SUCCESS.code.toString()))
    }

    @Test fun disabledDiagnosticsDoNotInvokeSuppliersDuringRealHttpSuccess() {
        val calls = AtomicLong()
        LoopbackHttpServer { LoopbackHttpServer.Response(200, "[]") }.use { server ->
            SyncDiagnostics.withTestConfiguration(
                false,
                { calls.incrementAndGet() },
                { calls.incrementAndGet() },
                { calls.incrementAndGet() },
            ) {
                assertEquals(200, GatewayHttp(server.origin, "token").get("/v1/events").code)
            }
        }
        assertEquals(0L, calls.get())
    }

    @Test fun backgroundProgressUsesOnlyNumericCountersWhenEnabled() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.gateway(received = 3, snapshotReceived = 5, progressed = 2, uploaded = 1, snapshotRemaining = 4, readiness = null)
        }

        val fields = traceFields(events.single())
        assertEquals(SyncTraceEvent.GATEWAY_PROGRESS.code, fields.getValue("event"))
        assertEquals(3L, fields.getValue(SyncTraceField.ROWS.code.toString()))
        assertEquals(5L, fields.getValue(SyncTraceField.PENDING.code.toString()))
        assertEquals(2L, fields.getValue(SyncTraceField.PROCESSED.code.toString()))
        assertEquals(1L, fields.getValue(SyncTraceField.COUNT.code.toString()))
        assertEquals(4L, fields.getValue(SyncTraceField.REMAINING.code.toString()))
    }

    @Test fun disabledBackgroundProgressDoesNotReadDiagnosticsSuppliers() {
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            BackgroundDiagnostics.gateway(received = 3, snapshotReceived = 5, progressed = 2, uploaded = 1, snapshotRemaining = 4, readiness = null)
        }
        assertEquals(0L, calls.get())
    }

    @Test fun gatewayReadinessFixtureRecordsCoreReadyAndBackfillState() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            val readiness = BackgroundDiagnostics.gatewayReadiness("""{"contacts_ready":true,"state":"ready"}""")
            BackgroundDiagnostics.gateway(received = 3, snapshotReceived = 5, progressed = 2, uploaded = 1, snapshotRemaining = 4, readiness = readiness)
        }

        val fields = traceFields(events.single())
        assertEquals(1L, fields.getValue(SyncTraceField.READY.code.toString()))
        assertEquals(0L, fields.getValue(SyncTraceField.BACKFILL_PENDING.code.toString()))
    }

    @Test fun gatewayBackfillFixtureRecordsPendingWithoutClaimingReady() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            val readiness = BackgroundDiagnostics.gatewayReadiness("""{"contacts_ready":false,"state":"backfill_pending"}""")
            BackgroundDiagnostics.gateway(received = 0, snapshotReceived = 0, progressed = 0, uploaded = 0, snapshotRemaining = 0, readiness = readiness)
        }

        val fields = traceFields(events.single())
        assertEquals(0L, fields.getValue(SyncTraceField.READY.code.toString()))
        assertEquals(1L, fields.getValue(SyncTraceField.BACKFILL_PENDING.code.toString()))
    }

    @Test fun malformedGatewayReadinessIsDroppedWithoutDiagnosticsFailure() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            assertEquals(null, BackgroundDiagnostics.gatewayReadiness("not-json"))
            BackgroundDiagnostics.gateway(received = 0, snapshotReceived = 0, progressed = 0, uploaded = 0, snapshotRemaining = 0, readiness = null)
        }

        val fields = traceFields(events.single())
        assertFalse(fields.containsKey(SyncTraceField.READY.code.toString()))
        assertFalse(fields.containsKey(SyncTraceField.BACKFILL_PENDING.code.toString()))
    }

    @Test fun disabledGatewayReadinessDoesNotParseFixture() {
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            assertEquals(null, BackgroundDiagnostics.gatewayReadiness("not-json"))
        }
        assertEquals(0L, calls.get())
    }

    @Test fun contactSocketAndNotificationSummariesUseNumericFields() {
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            BackgroundDiagnostics.contact(
                full = false,
                report = ContactPassReport(ContactPassReport.Outcome.PARTIAL, observed = 7, captured = 5, applied = 2, deleted = 3, more = true),
            )
            BackgroundDiagnostics.socket(
                RemoteMessagingStatus.RECONNECTING,
                reconnects = 4,
                frames = BackgroundDiagnostics.SocketFrameCounts(ready = 1, event = 2, resync = 3, other = 4),
            )
            BackgroundDiagnostics.notification(active = 6, reconciled = 2, dismissed = 1)
        }

        val contact = traceFields(events[0])
        assertEquals(SyncTraceEvent.CONTACT_PROGRESS.code, contact.getValue("event"))
        assertEquals(1L, contact.getValue(SyncTraceField.MORE.code.toString()))
        assertEquals(5L, contact.getValue(SyncTraceField.PROCESSED.code.toString()))
        val socket = traceFields(events[1])
        assertEquals(SyncTraceEvent.SOCKET_STATE.code, socket.getValue("event"))
        assertEquals(4L, socket.getValue(SyncTraceField.COUNT.code.toString()))
        assertEquals(1L, socket.getValue(SyncTraceField.ROWS.code.toString()))
        assertEquals(2L, socket.getValue(SyncTraceField.CAPTURED.code.toString()))
        assertEquals(3L, socket.getValue(SyncTraceField.PROCESSED.code.toString()))
        assertEquals(4L, socket.getValue(SyncTraceField.PENDING.code.toString()))
        val notification = traceFields(events[2])
        assertEquals(SyncTraceEvent.NOTIFICATION_PROGRESS.code, notification.getValue("event"))
        assertEquals(6L, notification.getValue(SyncTraceField.ROWS.code.toString()))
    }

    @Test fun disabledContactSocketAndNotificationSummariesDoNoDiagnosticsWork() {
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            BackgroundDiagnostics.contact(false, ContactPassReport(ContactPassReport.Outcome.PARTIAL, more = true))
            BackgroundDiagnostics.socket(RemoteMessagingStatus.RECONNECTING, reconnects = 4)
            BackgroundDiagnostics.notification(active = 6, reconciled = 2, dismissed = 1)
        }
        assertEquals(0L, calls.get())
    }

    @Test fun synchronousKeepEnqueueRetainsTheFirstDiagnosticParent() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        WorkManagerTestInitHelper.initializeTestWorkManager(
            context,
            Configuration.Builder().setExecutor(SynchronousExecutor()).build(),
        )
        val events = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 1L }, events::add, recordingThread = Thread.currentThread()) {
            GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS, diagnosticParent = 41L)
            GatewayWork.enqueue(context, GatewayEnqueueCause.SETTINGS, diagnosticParent = 99L)
        }
        val requests = WorkManager.getInstance(context).getWorkInfosForUniqueWork(GatewayWork.NAME).get()
        assertEquals(1, requests.size)
        assertTrue(requests.single().state.isFinished.not())
        val enqueues = events.map(::traceFields).filter { it["event"] == SyncTraceEvent.GATEWAY_ENQUEUE.code }
        assertEquals(2, enqueues.size)
        assertEquals(41L, enqueues[0].getValue(SyncTraceField.PARENT_ID.code.toString()))
        assertEquals(99L, enqueues[1].getValue(SyncTraceField.PARENT_ID.code.toString()))
    }

    private fun traceFields(line: String): Map<String, Long> = line.split(' ').associate { token ->
        val (key, value) = token.split('=', limit = 2)
        key to value.toLong()
    }
}
