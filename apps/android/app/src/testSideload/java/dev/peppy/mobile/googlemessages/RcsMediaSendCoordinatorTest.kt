package dev.peppy.mobile.googlemessages

import java.io.File
import java.util.ArrayDeque
import java.util.concurrent.Executor
import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import uniffi.peppy_mobile_bindings.MobileBindingsException

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class RcsMediaSendCoordinatorTest {
    @Test fun `uploads before the ordinary native proof pipeline`() {
        val h = Harness()
        h.coordinator.submit(h.attachment)
        h.executor.runAll()
        assertEquals(listOf("decrypt", "uploading", "upload", "ready", "native_send"), h.events)
    }

    @Test fun `upload failure does not issue a permit and a later submission can retry`() {
        val h = Harness(uploadCode = "failed")
        h.coordinator.submit(h.attachment); h.executor.runAll()
        assertFalse(h.events.contains("native_send"))
        h.uploadCode = "ok"
        h.coordinator.submit(h.attachment); h.executor.runAll()
        assertEquals(1, h.events.count { it == "native_send" })
    }

    @Test fun `upload failure is durably accounted before a safe retry`() {
        val h = Harness(uploadCode = "failed")
        h.coordinator.submit(h.attachment); h.executor.runAll()
        assertEquals(listOf("decrypt", "uploading", "upload", "outcome"), h.events)
        h.uploadCode = "ok"
        h.coordinator.submit(h.attachment); h.executor.runAll()
        assertEquals(2, h.events.count { it == "upload" })
    }

    @Test fun `unknown native result is durably recorded and not retried by this execution`() {
        val h = Harness(nativeOutcome = RcsNativeSendOutcome.OUTCOME_UNKNOWN)
        h.coordinator.submit(h.attachment); h.executor.runAll()
        assertEquals(1, h.events.count { it == "native_send" })
        assertEquals("outcome_unknown", h.outcomes.single())
    }

    @Test fun `reference ready attachment reuses its upload and runs a fresh native proof`() {
        val h = Harness()
        h.coordinator.submit(h.attachment.copy(uploadRequired = false)); h.executor.runAll()
        assertEquals(listOf("native_send"), h.events)
    }

    @Test fun `early native group member change records a definite media refusal`() {
        val h = Harness(nativeOutcome = RcsNativeSendOutcome.MEMBERS_CHANGED)
        h.coordinator.submit(h.attachment.copy(uploadRequired = false)); h.executor.runAll()
        assertEquals(listOf("members_changed"), h.outcomes)
    }

    @Test fun `a phone rule hold at upload start is a no-op with no upload, outcome or status change`() {
        val h = Harness(uploadStartHeld = true)
        h.coordinator.submit(h.attachment); h.executor.runAll()

        assertEquals(listOf("decrypt", "uploading"), h.events)
        assertTrue(h.outcomes.isEmpty())
        assertEquals(0, h.statusChanges)
    }

    @Test fun `a decrypt failure for a held attachment writes one failed outcome, changes no status and rediscovers nothing`() {
        val executor = QueueExecutor()
        var statusChanges = 0
        var rediscoveries = 0
        val writes = mutableListOf<String>()
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()), RcsMediaTransferQueue(executor),
            object : RcsMediaSendCore {
                override fun decrypt(attachmentId: String, destinationDir: String): String = throw java.io.IOException("disk")
                override fun markUploading(attachment: RcsMediaAttachment) = error("unused")
                override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) = error("unused")
                override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) {
                    writes += outcome
                    throw MobileBindingsException.RuleHeld()
                }
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) = error("unused")
            },
            UnusedMediaGo, { _, _, _ -> error("unused") }, { 1L },
            statusChanged = { statusChanges++ },
            rediscover = { rediscoveries++ },
            sendCaption = { _, _ -> error("unused") },
        )

        coordinator.submit(RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u))
        executor.runAll()

        assertEquals(listOf("failed"), writes)
        assertEquals(0, statusChanges)
        assertEquals(0, rediscoveries)
    }

    @Test fun `a held native send records no media outcome and schedules nothing`() {
        val h = Harness(nativeOutcome = RcsNativeSendOutcome.HELD)
        h.coordinator.submit(h.attachment.copy(uploadRequired = false)); h.executor.runAll()

        assertEquals(listOf("native_send"), h.events)
        assertTrue(h.outcomes.isEmpty())
        assertEquals(0, h.statusChanges)
    }

    @Test fun `early refusal waits for an external wake instead of scheduling another discovery`() {
        val h = Harness(nativeOutcome = RcsNativeSendOutcome.REFUSED)
        h.coordinator.submit(h.attachment.copy(uploadRequired = false)); h.executor.runAll()

        assertEquals(1, h.events.count { it == "native_send" })
        assertTrue(h.outcomes.isEmpty())
        assertEquals(0, h.statusChanges)
    }

    @Test fun `carrier only attachment waits without outcome status or rediscovery`() {
        val h = Harness(nativeOutcome = RcsNativeSendOutcome.CARRIER_ONLY)
        h.coordinator.submit(h.attachment.copy(uploadRequired = false)); h.executor.runAll()
        assertEquals(listOf("native_send"), h.events)
        assertTrue(h.outcomes.isEmpty())
        assertEquals(0, h.statusChanges)
        assertEquals(0, h.rediscoveries)
    }

    @Test fun `terminal progress callback can queue the next discovery after identity release`() {
        val executor = QueueExecutor()
        val queue = RcsMediaTransferQueue(executor)
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u, false)
        var continuationAccepted = false
        var continuations = 0
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()), queue,
            object : RcsMediaSendCore {
                override fun decrypt(attachmentId: String, destinationDir: String) = error("unused")
                override fun markUploading(attachment: RcsMediaAttachment) = error("unused")
                override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) = error("unused")
                override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) = Unit
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) = error("unused")
            },
            object : RcsMediaSendGo { override fun upload(path: File, attachment: RcsMediaAttachment) = error("unused") },
            { _, _, _ -> RcsNativeSendOutcome.MEMBERS_CHANGED }, { 1L },
            { continuationAccepted = queue.submit(attachment.identity) { continuations++ } },
            sendCaption = { _, _ -> error("unused") },
        )

        coordinator.submit(attachment)
        executor.runAll()

        assertTrue(continuationAccepted)
        assertEquals(1, continuations)
    }

    @Test fun `invalid request settles an empty upload as rejected`() {
        val h = Harness(uploadCode = "invalid_request")
        h.coordinator.submit(h.attachment); h.executor.runAll()

        assertEquals(listOf("rejected"), h.outcomes)
        assertFalse(h.events.contains("native_send"))
    }

    @Test fun `duplicate active submission restarts discovery without a gateway enqueue`() {
        val executor = QueueExecutor()
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u, false)
        var duplicateAccepted = true
        var statusChanges = 0
        var rediscoveries = 0
        lateinit var coordinator: RcsMediaSendCoordinator
        coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()), RcsMediaTransferQueue(executor),
            UnusedMediaCore, UnusedMediaGo,
            { _, _, _ ->
                // Submitted while the identity is still active, so the queue keeps only the duplicate's callback.
                duplicateAccepted = coordinator.submit(attachment)
                RcsNativeSendOutcome.SUBMITTED
            },
            { 1L },
            statusChanged = { statusChanges++ },
            rediscover = { rediscoveries++ },
            sendCaption = { _, _ -> error("unused") },
        )

        coordinator.submit(attachment)
        executor.runAll()

        assertFalse(duplicateAccepted)
        assertEquals(1, rediscoveries)
        // The only gateway enqueue is the real settlement's full callback.
        assertEquals(1, statusChanges)
    }

    @Test fun `a real settlement runs the full status callback and no discovery alone`() {
        val executor = QueueExecutor()
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u, false)
        var statusChanges = 0
        var rediscoveries = 0
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()), RcsMediaTransferQueue(executor),
            UnusedMediaCore, UnusedMediaGo,
            { _, _, _ -> RcsNativeSendOutcome.SUBMITTED }, { 1L },
            statusChanged = { statusChanges++ },
            rediscover = { rediscoveries++ },
            sendCaption = { _, _ -> error("unused") },
        )

        coordinator.submit(attachment)
        executor.runAll()

        assertEquals(1, statusChanges)
        assertEquals(0, rediscoveries)
    }

    @Test fun `caption serializes after attachment completion on the same media queue and triggers status change`() {
        val executor = QueueExecutor()
        val queue = RcsMediaTransferQueue(executor)
        val events = mutableListOf<String>()
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u, false)
        val command = RcsNativeCommand("command", "conversation", "recipient")
        var captionQueued = false
        var captionSubmission: Boolean? = null
        lateinit var coordinator: RcsMediaSendCoordinator
        coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            queue,
            UnusedMediaCore,
            UnusedMediaGo,
            send = { _, index, _ ->
                events += "media:$index:${queue.current()}"
                RcsNativeSendOutcome.SUBMITTED
            },
            nowMs = { 10L },
            statusChanged = {
                events += "status"
                if (!captionQueued) {
                    captionQueued = true
                    captionSubmission = coordinator.submitCaption(command)
                }
            },
            sendCaption = { captionCmd, _ ->
                events += "caption:${captionCmd.commandId}:${queue.current()}"
                RcsNativeSendOutcome.SUBMITTED
            },
        )

        assertTrue(coordinator.submit(attachment))
        executor.runAll()

        assertEquals(true, captionSubmission)
        assertEquals(
            listOf("media:0:command/0", "status", "caption:command:command/caption", "status"),
            events,
        )
    }

    @Test fun `caption members_changed and outcome_unknown publish durable caption outcome and wake`() {
        for ((nativeOutcome, expectedCode) in listOf(
            RcsNativeSendOutcome.MEMBERS_CHANGED to "members_changed",
            RcsNativeSendOutcome.OUTCOME_UNKNOWN to "outcome_unknown",
        )) {
            val executor = QueueExecutor()
            val captionOutcomes = mutableListOf<Triple<String, String, Long>>()
            var statusChanges = 0
            val coordinator = RcsMediaSendCoordinator(
                RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
                RcsMediaTransferQueue(executor),
                object : RcsMediaSendCore by UnusedMediaCore {
                    override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) {
                        captionOutcomes += Triple(commandId, outcome, atMs)
                    }
                },
                UnusedMediaGo,
                { _, _, _ -> error("unused") },
                { 42L },
                statusChanged = { statusChanges++ },
                sendCaption = { _, _ -> nativeOutcome },
            )

            assertTrue(coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer")))
            executor.runAll()

            assertEquals(listOf(Triple("cmd", expectedCode, 42L)), captionOutcomes)
            assertEquals(1, statusChanges)
        }
    }

    @Test fun `caption held refused carrier_only and pending invalid_request wait without spinning`() {
        for (nativeOutcome in listOf(
            RcsNativeSendOutcome.HELD,
            RcsNativeSendOutcome.REFUSED,
            RcsNativeSendOutcome.CARRIER_ONLY,
        )) {
            val executor = QueueExecutor()
            val captionOutcomes = mutableListOf<String>()
            var statusChanges = 0
            var sends = 0
            val coordinator = RcsMediaSendCoordinator(
                RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
                RcsMediaTransferQueue(executor),
                object : RcsMediaSendCore by UnusedMediaCore {
                    override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) {
                        captionOutcomes += outcome
                    }
                },
                UnusedMediaGo,
                { _, _, _ -> error("unused") },
                { 1L },
                statusChanged = { statusChanges++ },
                sendCaption = { _, _ -> sends++; nativeOutcome },
            )

            coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
            executor.runAll()

            assertEquals("send attempts for $nativeOutcome", 1, sends)
            assertTrue(captionOutcomes.isEmpty())
            assertEquals(0, statusChanges)
        }

        // Pre-admission exception -> InvalidRequest from recordCaptionOutcome("outcome_unknown") does not spin.
        val executor = QueueExecutor()
        var statusChanges = 0
        val writes = mutableListOf<Triple<String, String, Long>>()
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            RcsMediaTransferQueue(executor),
            object : RcsMediaSendCore by UnusedMediaCore {
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) {
                    writes += Triple(commandId, outcome, atMs)
                    throw MobileBindingsException.InvalidRequest()
                }
            },
            UnusedMediaGo,
            { _, _, _ -> error("unused") },
            { 1L },
            statusChanged = { statusChanges++ },
            sendCaption = { _, _ -> throw IllegalStateException("before admission") },
        )

        coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
        executor.runAll()
        assertEquals(listOf(Triple("cmd", "outcome_unknown", 1L)), writes)
        assertEquals(0, statusChanges)
    }

    @Test fun `caption persistence failure is contained without a wake`() {
        val executor = QueueExecutor()
        var sends = 0
        var wakes = 0
        val writes = mutableListOf<Triple<String, String, Long>>()
        val records = mutableListOf<String>()
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            RcsMediaTransferQueue(executor),
            object : RcsMediaSendCore by UnusedMediaCore {
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) {
                    writes += Triple(commandId, outcome, atMs)
                    throw MobileBindingsException.Database()
                }
            },
            UnusedMediaGo, { _, _, _ -> error("unused") }, { 42L },
            statusChanged = { wakes++ },
            sendCaption = { _, _ -> sends++; RcsNativeSendOutcome.OUTCOME_UNKNOWN },
        )
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
            executor.runAll()
        }
        assertEquals(listOf(Triple("cmd", "outcome_unknown", 42L)), writes)
        assertEquals(1, sends)
        assertEquals(0, wakes)
        assertEquals(listOf(16L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `settled members changed callback does not write or wake twice`() {
        for (caption in listOf(false, true)) {
            val executor = QueueExecutor()
            var wakes = 0
            val writes = mutableListOf<String>()
            val coordinator = RcsMediaSendCoordinator(
                RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
                RcsMediaTransferQueue(executor),
                object : RcsMediaSendCore by UnusedMediaCore {
                    override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) { writes += outcome }
                    override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) { writes += outcome }
                },
                UnusedMediaGo,
                { _, _, callback -> callback(); RcsNativeSendOutcome.MEMBERS_CHANGED }, { 1L },
                statusChanged = { wakes++ },
                sendCaption = { _, callback -> callback(); RcsNativeSendOutcome.MEMBERS_CHANGED },
            )
            if (caption) coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
            else coordinator.submit(RcsMediaAttachment("cmd", "conv", "peer", 0u, "id", "image/jpeg", "a.jpg", 1u, false))
            executor.runAll()
            assertTrue(writes.isEmpty())
            assertEquals(1, wakes)
        }
    }

    @Test fun `caption interruption preserves interrupt and records uncertainty`() {
        val executor = QueueExecutor()
        val writes = mutableListOf<String>()
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            RcsMediaTransferQueue(executor),
            object : RcsMediaSendCore by UnusedMediaCore {
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) { writes += outcome }
            },
            UnusedMediaGo, { _, _, _ -> error("unused") }, { 1L },
            sendCaption = { _, _ -> throw InterruptedException() },
        )
        try {
            coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
            executor.runAll()
            assertTrue(Thread.currentThread().isInterrupted)
            assertEquals(listOf("outcome_unknown"), writes)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `caption JVM error escapes instead of being treated as uncertainty`() {
        val executor = QueueExecutor()
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            RcsMediaTransferQueue(executor), UnusedMediaCore, UnusedMediaGo,
            { _, _, _ -> error("unused") }, { 1L },
            sendCaption = { _, _ -> throw AssertionError("fatal") },
        )
        coordinator.submitCaption(RcsNativeCommand("cmd", "conv", "peer"))
        org.junit.Assert.assertThrows(AssertionError::class.java) { executor.runAll() }
    }

    @Test fun `duplicate active caption submission deduplicates and restarts discovery once`() {
        val executor = QueueExecutor()
        val command = RcsNativeCommand("cmd", "conv", "peer")
        var duplicateAccepted = true
        var statusChanges = 0
        var rediscoveries = 0
        lateinit var coordinator: RcsMediaSendCoordinator
        coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            RcsMediaTransferQueue(executor),
            UnusedMediaCore,
            UnusedMediaGo,
            { _, _, _ -> error("unused") },
            { 1L },
            statusChanged = { statusChanges++ },
            rediscover = { rediscoveries++ },
            sendCaption = { _, _ ->
                duplicateAccepted = coordinator.submitCaption(command)
                RcsNativeSendOutcome.SUBMITTED
            },
        )

        assertTrue(coordinator.submitCaption(command))
        executor.runAll()

        assertFalse(duplicateAccepted)
        assertEquals(1, rediscoveries)
        assertEquals(1, statusChanges)
    }

    @Test fun `caption refusal callback invokes statusChanged once after lease release`() {
        val executor = QueueExecutor()
        val queue = RcsMediaTransferQueue(executor)
        val command = RcsNativeCommand("cmd", "conv", "peer")
        val events = mutableListOf<String>()
        var statusChanges = 0
        var reenterAccepted = false
        val coordinator = RcsMediaSendCoordinator(
            RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()),
            queue,
            UnusedMediaCore,
            UnusedMediaGo,
            { _, _, _ -> error("unused") },
            { 1L },
            statusChanged = {
                statusChanges++
                events += "status:${queue.current()}"
                reenterAccepted = queue.submit("${command.commandId}/caption") {}
            },
            sendCaption = { _, onRefusalRecorded ->
                events += "send:${queue.current()}"
                onRefusalRecorded()
                assertEquals(0, statusChanges)
                RcsNativeSendOutcome.REFUSED
            },
        )

        assertTrue(coordinator.submitCaption(command))
        executor.runAll()

        assertEquals(listOf("send:cmd/caption", "status:null"), events)
        assertEquals(1, statusChanges)
        assertTrue(reenterAccepted)
    }

    private object UnusedMediaCore : RcsMediaSendCore {
        override fun decrypt(attachmentId: String, destinationDir: String) = error("unused")
        override fun markUploading(attachment: RcsMediaAttachment) = error("unused")
        override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) = error("unused")
        override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) = Unit
        override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) = error("unused")
    }

    private object UnusedMediaGo : RcsMediaSendGo {
        override fun upload(path: File, attachment: RcsMediaAttachment) = error("unused")
    }

    private class Harness(
        var uploadCode: String = "ok",
        var nativeOutcome: RcsNativeSendOutcome = RcsNativeSendOutcome.SUBMITTED,
        var uploadStartHeld: Boolean = false,
    ) {
        val executor = QueueExecutor()
        val files = RcsMediaPrivateFiles(ApplicationProvider.getApplicationContext<Context>()).also { it.sweep() }
        val events = mutableListOf<String>()
        val outcomes = mutableListOf<String>()
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "a.jpg", 1u)
        val coordinator = RcsMediaSendCoordinator(files, RcsMediaTransferQueue(executor), object : RcsMediaSendCore {
            override fun decrypt(attachmentId: String, destinationDir: String): String { events += "decrypt"; return File(destinationDir, "${java.util.UUID.randomUUID()}.bin").also { it.writeText("plain") }.toString() }
            override fun markUploading(attachment: RcsMediaAttachment) {
                events += "uploading"
                if (uploadStartHeld) throw MobileBindingsException.RuleHeld()
            }
            override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) { events += "ready" }
            override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) { events += "outcome"; outcomes += outcome }
            override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) = error("unused")
        }, object : RcsMediaSendGo {
            override fun upload(path: File, attachment: RcsMediaAttachment): RcsMediaUploadResult { events += "upload"; return RcsMediaUploadResult(uploadCode, if (uploadCode == "ok") "ref" else null) }
        }, { _, _, _ -> events += "native_send"; nativeOutcome }, { 1L }, { statusChanges++ }, rediscover = { rediscoveries++ }, sendCaption = { _, _ -> error("unused") })
        var statusChanges = 0
        var rediscoveries = 0
    }
    private class QueueExecutor : Executor { private val tasks = ArrayDeque<Runnable>(); override fun execute(command: Runnable) { tasks += command }; fun runAll() { while (tasks.isNotEmpty()) tasks.removeFirst().run() } }
}
