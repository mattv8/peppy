package dev.peppy.mobile

import android.app.Activity
import android.content.Intent
import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.mms.MmsCarrier
import dev.peppy.mobile.mms.MmsDispatcher
import dev.peppy.mobile.mms.MmsLimits
import dev.peppy.mobile.telephony.SimRoutes
import java.io.File
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeSendResult


@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class MmsCallbacksTest : GatewayTestBase() {

    @Test fun cleanupBatchesRemovalsAndSkipsEmptyCommit() {
        val prefs = context.getSharedPreferences("peppy-mms-callbacks", android.content.Context.MODE_PRIVATE)
        var commits = 0
        val wrapped = object : android.content.ContextWrapper(context) {
            override fun getSharedPreferences(name: String, mode: Int): android.content.SharedPreferences {
                val original = super.getSharedPreferences(name, mode)
                return object : android.content.SharedPreferences by original {
                    override fun edit(): android.content.SharedPreferences.Editor {
                        val editor = original.edit()
                        return object : android.content.SharedPreferences.Editor by editor {
                            override fun commit(): Boolean { commits++; return editor.commit() }
                        }
                    }
                }
            }
        }
        val store = MmsCallbackStore(wrapped, now = { TimeUnit.DAYS.toMillis(10) }, pendingCommandIds = { emptySet() })
        store.cleanup()
        assertEquals(0, commits)
        val ids = List(2) { UUID.randomUUID().toString() }
        ids.forEach { id -> prefs.edit().putString("command:$id", """{"created":1,"activity":1,"state":"pending"}""").commit() }
        store.cleanup()
        store.cleanup()
        assertEquals(1, commits)
        ids.forEach { assertFalse(store.contains(it)) }
    }

    @Test fun cleanupSkipsPendingLookupWithoutValidFitDirectories() {
        File(context.noBackupFilesDir, "mms-fit").deleteRecursively()
        var lookups = 0
        val store = MmsCallbackStore(context, pendingCommandIds = { lookups++; emptySet() })
        store.cleanup()
        assertEquals(0, lookups)
        fit(UUID.randomUUID().toString()).mkdirs()
        store.cleanup()
        assertEquals(1, lookups)
    }

    private class RecordingMmsCarrier : MmsCarrier {
        val calls = mutableListOf<Unit>()
        override fun send(subscriptionId: Int, pdu: android.net.Uri, sent: android.app.PendingIntent) {
            calls += Unit
        }
    }

    @Before
    fun clearMmsCallbackAndPduState() {
        context.getSharedPreferences("peppy-mms-callbacks", android.content.Context.MODE_PRIVATE).edit().clear().commit()
        File(context.filesDir, "mms-pdu").deleteRecursively()
    }


    private fun pdu(id: String) = File(context.filesDir, "mms-pdu/$id.pdu")
    private fun trial(id: String) = File(context.filesDir, "mms-pdu/.mms-fit-$id.pdu")
    private fun fit(id: String) = File(context.noBackupFilesDir, "mms-fit/$id")
    private fun callback(id: String) = Intent(MmsStatusReceiver.ACTION).setData(android.net.Uri.parse("peppy-mms://callback/$id"))
    private fun pendingResult(code: Int) = android.content.BroadcastReceiver.PendingResult::class.java.declaredConstructors
        .single { it.parameterCount == 9 }.let { constructor ->
            constructor.isAccessible = true
            constructor.newInstance(code, null, null, 0, true, false, null, 0, 0)
        }

    private fun attachPending(receiver: android.content.BroadcastReceiver, code: Int) {
        android.content.BroadcastReceiver::class.java
            .getDeclaredMethod("setPendingResult", android.content.BroadcastReceiver.PendingResult::class.java)
            .invoke(receiver, pendingResult(code))
    }

    @Test
    fun pendingAndUnknownAttemptsAgeAfterSevenDaysButOwedEvidenceDoesNot() {
        var now = TimeUnit.DAYS.toMillis(10)
        val store = MmsCallbackStore(context, now = { now })
        val pending = UUID.randomUUID().toString()
        val unknown = UUID.randomUUID().toString()
        val owed = UUID.randomUUID().toString()
        listOf(pending, unknown, owed).forEach { id ->
            pdu(id).parentFile!!.mkdirs(); pdu(id).writeBytes(byteArrayOf(1)); assertTrue(store.register(id))
        }
        assertTrue(store.unknown(unknown, 1234))
        assertTrue(store.record(owed, NativeSendResult.SENT))

        now += TimeUnit.DAYS.toMillis(7) + 1
        store.cleanup()

        assertFalse("a missing callback cannot retain plaintext forever", pdu(pending).exists())
        assertFalse(pdu(unknown).exists())
        assertFalse(store.contains(pending))
        assertFalse(store.contains(unknown))
        assertTrue("unreplayed callback evidence is never expired", pdu(owed).exists())
        assertEquals(listOf(owed to NativeSendResult.SENT), store.owed())
    }

    @Test fun cleanupReclaimsOnlyStaleInactiveFitTrials() {
        var now = TimeUnit.DAYS.toMillis(10)
        val stale = UUID.randomUUID().toString()
        val active = UUID.randomUUID().toString()
        val recent = UUID.randomUUID().toString()
        val store = MmsCallbackStore(context, now = { now })
        listOf(stale, active, recent).forEach { id -> trial(id).parentFile!!.mkdirs(); trial(id).writeText("plaintext") }
        assertTrue(store.register(active))
        trial(stale).setLastModified(now - TimeUnit.DAYS.toMillis(7) - 1)
        trial(active).setLastModified(now - TimeUnit.DAYS.toMillis(7) - 1)

        store.cleanup()

        assertFalse(trial(stale).exists())
        assertTrue(trial(active).exists())
        assertTrue(trial(recent).exists())
    }

    @Test
    fun budgetCountsTemporaryRegularFilesAndIgnoresSymlinks() {
        val directory = File(context.filesDir, "mms-pdu").apply { mkdirs() }
        val store = MmsCallbackStore(context)
        val temporary = File(directory, ".mms-pdu-budget.tmp")
        java.io.RandomAccessFile(temporary, "rw").use { it.setLength(512L * 1024 * 1024) }
        assertFalse("temporary compose output must count toward the hard ceiling", store.hasBudget(1))

        temporary.delete()
        val external = File.createTempFile("outside-mms", ".bin").apply { writeBytes(ByteArray(16)); deleteOnExit() }
        val link = File(directory, "${UUID.randomUUID()}.pdu")
        try {
            java.nio.file.Files.createSymbolicLink(link.toPath(), external.toPath())
            assertTrue(store.hasBudget(512L * 1024 * 1024))
        } catch (_: UnsupportedOperationException) {
            // Some filesystems used by test runners do not support symbolic links.
        }
    }

    @Test
    fun successfulCallbackRecordsSentNotDeliveredAndDeletesVerifiedPdu() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        assertEquals("mms", client.pendingCommands().single { it.commandId == command }.message.transport)
        assertEquals(uniffi.peppy_mobile_bindings.NativePermitState.PERMIT, client.beginSendAttempt(command).state)
        client.recordSendResult(command, NativeSendResult.SUBMITTED)
        val store = MmsCallbackStore(context)
        assertTrue(store.register(command))
        pdu(command).parentFile!!.mkdirs(); pdu(command).writeText("private plaintext pdu")
        fit(command).mkdirs(); File(fit(command), "fit.jpg").writeText("private fitted image")

        assertTrue(store.record(command, NativeSendResult.SENT))
        assertTrue(MmsCallbackReconciler.apply(client, store, command, NativeSendResult.SENT))

        assertEquals("Sent", client.beginSendAttempt(command).existingSendState)
        assertFalse("confirmed core acceptance releases the PDU", pdu(command).exists())
        assertFalse("confirmed core acceptance releases fitted plaintext", fit(command).exists())
        assertTrue(store.owed().isEmpty())
    }

    @Test
    fun cleanupDeletesOnlyFitDirectoriesWithoutPendingOrInflightCommands() {
        val orphan = UUID.randomUUID().toString()
        val pending = UUID.randomUUID().toString()
        fit(orphan).mkdirs(); File(fit(orphan), "fit.jpg").writeText("orphan plaintext")
        fit(pending).mkdirs(); File(fit(pending), "fit.jpg").writeText("pending plaintext")
        val store = MmsCallbackStore(context, pendingCommandIds = { setOf(pending) })

        store.cleanup()

        assertFalse(fit(orphan).exists())
        assertTrue(fit(pending).exists())
    }

    @Test
    fun orphanSweepFiltersProtectedDirectoriesBeforeItsBoundedLimit() {
        val protected = (1..64).map { UUID.randomUUID().toString() }
        val orphan = UUID.randomUUID().toString()
        protected.forEach { id -> fit(id).mkdirs() }
        fit(orphan).mkdirs()
        val store = MmsCallbackStore(context, pendingCommandIds = { protected.toSet() })

        store.cleanup()

        assertFalse("eligible orphan is not starved behind protected directories", fit(orphan).exists())
        assertTrue(fit(protected.first()).exists())
    }

    @Test
    fun transientTypedCoreErrorKeepsOwedEvidenceForReplay() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        client.beginSendAttempt(command)
        val store = MmsCallbackStore(context)
        assertTrue(store.register(command))
        assertTrue(store.record(command, NativeSendResult.SENT))
        NativeGateway.closeForTest()

        assertFalse(MmsCallbackReconciler.apply(client, store, command, NativeSendResult.SENT))
        assertEquals(listOf(command to NativeSendResult.SENT), store.owed())
    }


    @Test
    fun permanentTypedCoreRefusalSettlesOwedEvidence() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        client.beginSendAttempt(command)
        client.recordSendResult(command, NativeSendResult.FAILED_BEFORE_SUBMISSION)
        val store = MmsCallbackStore(context)
        assertTrue(store.register(command)); assertTrue(store.record(command, NativeSendResult.SENT))

        assertFalse(MmsCallbackReconciler.apply(client, store, command, NativeSendResult.SENT))
        assertTrue("InvalidRequest is a permanent illegal transition", store.owed().isEmpty())
    }

    @Test
    fun unknownThenLateSuccessIsAppliedOnceAndNeverCausesAResend() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        client.beginSendAttempt(command)
        client.recordSendResult(command, NativeSendResult.SUBMITTED)
        val store = MmsCallbackStore(context)
        assertTrue(store.register(command))

        assertNull(MmsStatusReceiver.handle(context, callback(command), 12_345))
        assertEquals("SubmittedToOs", client.beginSendAttempt(command).existingSendState)
        assertEquals(NativeSendResult.SENT, MmsStatusReceiver.handle(context, callback(command), Activity.RESULT_OK))
        assertEquals("Sent", client.beginSendAttempt(command).existingSendState)
        assertNull("late duplicates do not create another outcome", MmsStatusReceiver.handle(context, callback(command), Activity.RESULT_OK))
        assertEquals(uniffi.peppy_mobile_bindings.NativePermitState.ALREADY_ATTEMPTED, client.beginSendAttempt(command).state)
    }

    @Test
    fun receiverReadsOrderedResultCodeBeforeGoAsync() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        client.beginSendAttempt(command)
        client.recordSendResult(command, NativeSendResult.SUBMITTED)
        assertTrue(MmsCallbackStore(context).register(command))
        val previous: Executor = ReceiverWork.executor
        val previousEvidence: Executor = ReceiverWork.evidenceExecutor
        val previousApply: Executor = ReceiverWork.callbackApplyExecutor
        ReceiverWork.executor = Executor { it.run() }
        ReceiverWork.evidenceExecutor = Executor { it.run() }
        ReceiverWork.callbackApplyExecutor = Executor { it.run() }
        try {
            val receiver = MmsStatusReceiver()
            attachPending(receiver, Activity.RESULT_OK)
            receiver.onReceive(context, callback(command))
        } finally {
            ReceiverWork.executor = previous
            ReceiverWork.evidenceExecutor = previousEvidence
            ReceiverWork.callbackApplyExecutor = previousApply
        }
        assertEquals("Sent", client.beginSendAttempt(command).existingSendState)
    }

    @Test
    fun asyncReceiverPersistsMmsEvidenceWhenCallbackApplyIsRejectedThenReplayPreventsResend() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, SimRoutes.routeId(3), "group", listOf("+15551234567", "+15557654321"))
        client.beginSendAttempt(command)
        client.recordSendResult(command, NativeSendResult.SUBMITTED)
        assertTrue(MmsCallbackStore(context).register(command))
        val previousEvidence = ReceiverWork.evidenceExecutor
        val previousApply = ReceiverWork.callbackApplyExecutor
        val previousSchedule = GatewayScheduler.schedule
        val recoveryScheduled = CountDownLatch(2)
        ReceiverWork.evidenceExecutor = Executor { it.run() }
        ReceiverWork.callbackApplyExecutor = Executor { throw RejectedExecutionException() }
        GatewayScheduler.schedule = { _, cause ->
            assertEquals(GatewayEnqueueCause.MMS_CALLBACK, cause)
            recoveryScheduled.countDown()
        }
        try {
            val receiver = MmsStatusReceiver()
            attachPending(receiver, Activity.RESULT_OK)
            receiver.onReceive(context, callback(command))
            assertEquals(listOf(command to NativeSendResult.SENT), MmsCallbackStore(context).owed())
            assertEquals("SubmittedToOs", client.beginSendAttempt(command).existingSendState)
            assertTrue("the rejected apply recovery reaches the test scheduler", recoveryScheduled.await(2, TimeUnit.SECONDS))
            val store = MmsCallbackStore(context)
            assertEquals(1, MmsCallbackReconciler.replay(client, store))
            assertEquals("Sent", client.beginSendAttempt(command).existingSendState)
            assertTrue(store.owed().isEmpty())
            val carrier = RecordingMmsCarrier()
            MmsDispatcher(context, client, carrier, SimRoutes.current(3), true, true, { MmsLimits(300L * 1024, 20, true, MmsLimits.Source.FALLBACK) }).dispatch()
            assertTrue("replayed callback never reacquires a carrier send permit", carrier.calls.isEmpty())
        } finally {
            ReceiverWork.evidenceExecutor = previousEvidence
            ReceiverWork.callbackApplyExecutor = previousApply
            GatewayScheduler.schedule = previousSchedule
        }
    }

    @Test
    fun unknownAsyncMmsCallbackNeverCreatesOwedSentEvidence() {
        val command = UUID.randomUUID().toString()
        assertTrue(MmsCallbackStore(context).register(command))
        val previousEvidence = ReceiverWork.evidenceExecutor
        val previousApply = ReceiverWork.callbackApplyExecutor
        ReceiverWork.evidenceExecutor = Executor { it.run() }
        ReceiverWork.callbackApplyExecutor = Executor { throw RejectedExecutionException() }
        try {
            val receiver = MmsStatusReceiver()
            attachPending(receiver, 12_345)
            receiver.onReceive(context, callback(command))
            assertTrue(MmsCallbackStore(context).owed().isEmpty())
        } finally {
            ReceiverWork.evidenceExecutor = previousEvidence
            ReceiverWork.callbackApplyExecutor = previousApply
        }
    }
}
