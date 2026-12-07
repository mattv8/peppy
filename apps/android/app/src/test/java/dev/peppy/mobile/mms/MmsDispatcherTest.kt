package dev.peppy.mobile.mms

import android.app.PendingIntent
import android.graphics.Bitmap
import android.net.Uri
import androidx.core.content.FileProvider
import dev.peppy.mobile.MmsCallbackStore
import dev.peppy.mobile.CarrierDispatchPass
import dev.peppy.mobile.RcsSendWake
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.SharedVault
import dev.peppy.mobile.granted
import dev.peppy.mobile.mms.pdu.MmsPduComposer
import dev.peppy.mobile.telephony.SimRoute
import dev.peppy.mobile.telephony.SimRoutes
import java.io.File
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeComposeDraftUpdate
import uniffi.peppy_mobile_bindings.NativePermit
import uniffi.peppy_mobile_bindings.NativePermitState
import uniffi.peppy_mobile_bindings.NativeRcsLinkState


private class FakeMmsCarrier(var failure: RuntimeException? = null) : MmsCarrier {
    data class Call(val subscriptionId: Int, val pdu: Uri, val sent: PendingIntent)
    val calls = mutableListOf<Call>()
    override fun send(subscriptionId: Int, pdu: Uri, sent: PendingIntent) {
        failure?.let { throw it }
        calls += Call(subscriptionId, pdu, sent)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class MmsDispatcherTest : GatewayTestBase() {

    @Test
    fun interruptedDispatchRecordsCompletedSubmissions() {
        val client = enrollAndUnlock()
        queueMms(client, "first", listOf("+15551234567", "+15557654321"))
        queueMms(client, "second", listOf("+15550000001", "+15550000002"))
        var calls = 0
        val records = mutableListOf<String>()
        try {
            SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, records::add) {
                MmsDispatcher(context, client, FakeMmsCarrier(), routes, true, true, {
                    if (++calls == 2) throw IllegalStateException("limits")
                    generous
                }).dispatch()
            }
            fail("expected limits error")
        } catch (_: IllegalStateException) {
            assertTrue(records.single().contains(" 97=1"))
        }
    }

    @Test
    fun proofBlockedIdsIncludeNormalAndRefusalPermitRequests() {
        val client = enrollAndUnlock()
        val normal = queueMms(client, "normal", listOf("+15551234567", "+15557654321")).first
        val invalid = queueMms(client, "invalid", listOf("+15550000001", "+15550000002")).first
        val blocked = object : NativeClientInterface by client {
            override fun pendingCommands() = client.pendingCommands().map {
                if (it.commandId == invalid) it.copy(message = it.message.copy(recipients = emptyList())) else it
            }
            override fun beginSendAttempt(commandId: String) =
                uniffi.peppy_mobile_bindings.NativePermit(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE, null, null)
        }

        val summary = MmsDispatcher(context, blocked, FakeMmsCarrier(), routes, true, true, { generous }).dispatch()

        assertEquals(setOf(normal, invalid), summary.proofBlockedCommandIds)
        assertEquals(2, summary.carrierOnlyProofBlocked)
        assertEquals(2, summary.waiting)

        val other = object : NativeClientInterface by blocked {
            override fun beginSendAttempt(commandId: String) =
                uniffi.peppy_mobile_bindings.NativePermit(NativePermitState.MAPPING_UNPROVEN, null, null)
        }
        val otherSummary = MmsDispatcher(context, other, FakeMmsCarrier(), routes, true, true, { generous }).dispatch()
        assertTrue(otherSummary.proofBlockedCommandIds.isEmpty())
        assertEquals(0, otherSummary.carrierOnlyProofBlocked)

        val sink = object : LinkedHashSet<String>() {
            var additions = 0
            override fun add(element: String): Boolean { additions++; return super.add(element) }
        }
        val normalSummary = MmsDispatcher(context, blocked, FakeMmsCarrier(), routes, true, true, { generous }).dispatch(proofBlockedSink = sink)
        assertEquals(setOf(normal, invalid), sink)
        assertEquals(sink, normalSummary.proofBlockedCommandIds)
        assertEquals(2, sink.additions)
        sink.clear()
        MmsDispatcher(context, other, FakeMmsCarrier(), routes, true, true, { generous }).dispatch(proofBlockedSink = sink)
        assertTrue(sink.isEmpty())
        assertEquals(2, sink.additions)
    }

    @Test
    fun ruleHeldPermitWaitsWithoutRefusalProofBlockOrCarrierCall() {
        val client = enrollAndUnlock()
        val held = queueMms(client, "held", listOf("+15551234567", "+15557654321")).first
        queueMms(client, "second", listOf("+15550000001", "+15550000002"))
        val ruleHeld = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String): uniffi.peppy_mobile_bindings.NativePermit =
                if (commandId == held) uniffi.peppy_mobile_bindings.NativePermit(NativePermitState.RULE_HELD, null, null)
                else client.beginSendAttempt(commandId)
        }
        val carrier = FakeMmsCarrier()
        val proofSink = mutableSetOf<String>()

        val summary = MmsDispatcher(context, ruleHeld, carrier, routes, true, true, { generous })
            .dispatch(proofBlockedSink = proofSink)

        assertEquals(1, summary.waiting)
        assertEquals(1, summary.submitted)
        assertEquals(0, summary.carrierOnlyProofBlocked)
        assertTrue(summary.proofBlockedCommandIds.isEmpty())
        assertTrue(proofSink.isEmpty())
        assertEquals("only the command behind the held one reaches the carrier", 1, carrier.calls.size)
    }

    @Test
    fun proofObservedBeforeSameDispatchErrorReachesWake() {
        val client = enrollAndUnlock()
        val first = queueMms(client, "first", listOf("+15551234567", "+15557654321")).first
        queueMms(client, "second", listOf("+15550000001", "+15550000002"))
        val failure = MobileBindingsException.Database()
        var attempts = 0
        val blocked = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String): uniffi.peppy_mobile_bindings.NativePermit {
                if (++attempts == 2) throw failure
                return uniffi.peppy_mobile_bindings.NativePermit(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE, null, null)
            }
        }
        val pass = CarrierDispatchPass()
        val wakes = mutableListOf<Set<String>>()
        RcsSendWake.proofBlockedListener = { wakes += it.toSet() }
        try {
            try {
                pass.dispatch({
                    MmsDispatcher(context, blocked, FakeMmsCarrier(), routes, true, true, { generous }).dispatch(proofBlockedSink = pass.proofBlocked)
                }, { error("sms should not run") })
                fail("expected database error")
            } catch (error: MobileBindingsException.Database) {
                assertSame(failure, error)
            }
            pass.notifyWakes(false)
            assertEquals(listOf(setOf(first)), wakes)
        } finally { RcsSendWake.proofBlockedListener = null }
    }

    @Before
    fun clearMmsCallbackAndPduState() {
        context.getSharedPreferences("peppy-mms-callbacks", android.content.Context.MODE_PRIVATE).edit().clear().commit()
        File(context.filesDir, "mms-pdu").deleteRecursively()
        // AndroidX caches a PathStrategy only by authority. Robolectric gives each test a new
        // filesDir while loading FileProvider outside that sandbox, so stale roots must be reset.
        val cacheField = FileProvider::class.java.getDeclaredField("sCache").apply { isAccessible = true }
        val cache = cacheField.get(null) as MutableMap<*, *>
        synchronized(cache) { cache.clear() }
    }


    private val routes = SimRoutes.current(defaultSmsSubscriptionId = 3)
    private val route = SimRoutes.routeId(3)
    private val generous = MmsLimits(300L * 1024, 20, true, MmsLimits.Source.FALLBACK)
    private var mmsCursor = 0

    private fun dispatcher(
        client: NativeClient,
        carrier: MmsCarrier,
        granted: Boolean = true,
        enabled: Boolean = true,
        current: List<SimRoute> = routes,
        cap: MmsLimits = generous,
    ) = MmsDispatcher(context, client, carrier, current, granted, enabled, { cap })

    /** A text to one number is plain text, so a one-to-one MMS command needs an attachment. */
    private fun picture(): File =
        File.createTempFile("picture", ".png").apply { writeBytes(byteArrayOf(1)); deleteOnExit() }

    private fun queueMms(
        gateway: NativeClient,
        body: String,
        recipients: List<String>,
        attachment: File? = null,
        mediaType: String = "image/png",
        installMedia: Boolean = true,
    ): Pair<String, String?> {
        val desktop = SharedVault.desktop
        val prepared = attachment?.let { desktop.prepareAttachment(it.path, mediaType, "photo.${mediaType.substringAfter('/')}") }
        val draft = desktop.createComposeDraft(null)
        val routeJson = org.json.JSONObject().put("gateway_device_id", deviceId).put("subscription_id", route).toString()
        val saved = desktop.saveComposeDraft(
            draft.draftId,
            draft.revision,
            NativeComposeDraftUpdate(body, recipients, listOfNotNull(prepared?.attachmentId), routeJson),
        )
        val queued = desktop.sendComposeDraft(saved.draftId, saved.revision)
        prepared?.let { desktop.markAttachmentUploaded(it.attachmentId, UUID.randomUUID().toString()) }
        val wire = desktop.pendingOutboxJson().single { org.json.JSONObject(it).getString("envelope_id") == queued.envelopeId }
        desktop.ackOutbox(queued.envelopeId)
        gateway.ingestRaw(wire.toByteArray(), (++mmsCursor).toString())
        gateway.applyPending(50uL)
        if (prepared != null && installMedia) {
            val downloaded = File.createTempFile("peppy-download", ".ppss").apply {
                writeBytes(File(desktop.nativeCipherFileForUpload(prepared.attachmentId)).readBytes())
                deleteOnExit()
            }
            gateway.installDownloadedAttachment(prepared.attachmentId, downloaded.path)
        }
        return queued.commandId to prepared?.attachmentId
    }

    @Test
    fun textOnlyGroupCreatesOnePduAndSubmitsExactlyOnce() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "group hello", listOf("+15551234567", "+15557654321"))
        assertEquals("mms", client.pendingCommands().single { it.commandId == command }.message.transport)
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier).dispatch()
        assertEquals(summary.toString(), 1, summary.submitted)
        val pdu = File(context.filesDir, "mms-pdu/$command.pdu")
        assertTrue(pdu.isFile)
        assertTrue(pdu.readBytes().toString(Charsets.ISO_8859_1).contains("group hello"))
        assertEquals(3, carrier.calls.single().subscriptionId)
        assertEquals("SubmittedToOs", client.beginSendAttempt(command).existingSendState)

        dispatcher(client, carrier).dispatch()
        assertEquals("a consumed permit is never resent", 1, carrier.calls.size)
    }

    @Test
    fun mediaOnlyCreatesOnePduAndReleasesPlaintextHandle() {
        val client = enrollAndUnlock()
        val image = File.createTempFile("peppy-mms", ".png").apply { writeBytes(ByteArray(128) { it.toByte() }); deleteOnExit() }
        val (command, attachmentId) = queueMms(client, "", listOf("+15551234567"), image)
        val probe = client.openNativePlaintextFile(checkNotNull(attachmentId))
        val plaintextDirectory = File(probe.nativePlaintextPath()).parentFile!!
        probe.close()
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier).dispatch()
        assertEquals(summary.toString(), 1, summary.submitted)
        assertEquals(1, carrier.calls.size)
        assertTrue(File(context.filesDir, "mms-pdu/$command.pdu").length() > image.length())
        assertFalse("native plaintext handles are closed after compose", plaintextDirectory.listFiles()?.any() == true)
    }

    @Test
    fun disabledPreflightConsumesNoPermit() {
        val client = enrollAndUnlock()
        val (id, _) = queueMms(client, "disabled", listOf("+15551234567", "+15557654321"))
        dispatcher(client, FakeMmsCarrier(), enabled = false).dispatch()
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(id).state)
    }

    @Test
    fun missingPermissionConsumesNoPermit() {
        val client = enrollAndUnlock()
        val (id, _) = queueMms(client, "permission", listOf("+15551234567", "+15557654321"))
        dispatcher(client, FakeMmsCarrier(), granted = false).dispatch()
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(id).state)
    }

    @Test
    fun stoppedDuringLimitsLookupDoesNotIssueAnInvalidShapeRefusalPermit() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "group", listOf("+15551234567", "+15557654321"))
        val stopped = AtomicBoolean(false)
        val carrier = FakeMmsCarrier()

        MmsDispatcher(context, client, carrier, routes, true, true, {
            stopped.set(true)
            generous.copy(maximumRecipients = 1)
        }, mayIssueEffect = { !stopped.get() }).dispatch()

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun routeChangeDuringLimitsLookupLeavesTheCommandPending() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "group", listOf("+15551234567", "+15557654321"))
        var current = routes
        val carrier = FakeMmsCarrier()

        MmsDispatcher(context, client, carrier, routes, true, true, {
            current = SimRoutes.current(defaultSmsSubscriptionId = 4)
            generous.copy(maximumRecipients = 1)
        }, currentRoutes = { current }).dispatch()

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun stoppedDuringPduPreparationDoesNotIssueValidationRefusalPermit() {
        val client = enrollAndUnlock()
        val attachment = File.createTempFile("peppy", ".bin").apply { writeBytes(ByteArray(4_096)); deleteOnExit() }
        val (command, _) = queueMms(client, "", listOf("+15551234567"), attachment, "application/octet-stream")
        val stopped = AtomicBoolean(false)
        val carrier = FakeMmsCarrier()
        MmsPduComposer.afterPartSizeReadForTest = { stopped.set(true) }
        try {
            MmsDispatcher(context, client, carrier, routes, true, true, { generous.copy(maximumPduBytes = 512) }, mayIssueEffect = { !stopped.get() }).dispatch()
        } finally {
            MmsPduComposer.afterPartSizeReadForTest = null
        }

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun routeChangeDuringPduValidationFailureLeavesTheCommandPending() {
        val client = enrollAndUnlock()
        val attachment = File.createTempFile("peppy", ".bin").apply { writeBytes(ByteArray(4_096)); deleteOnExit() }
        val (command, _) = queueMms(client, "", listOf("+15551234567"), attachment, "application/octet-stream")
        var current = routes
        val carrier = FakeMmsCarrier()
        MmsPduComposer.afterPartSizeReadForTest = { current = SimRoutes.current(defaultSmsSubscriptionId = 4) }
        try {
            MmsDispatcher(context, client, carrier, routes, true, true, { generous.copy(maximumPduBytes = 512) }, currentRoutes = { current }).dispatch()
        } finally {
            MmsPduComposer.afterPartSizeReadForTest = null
        }

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun routeChangeAfterPduPreparationDoesNotIssuePermitOrReroute() {
        val client = enrollAndUnlock()
        val attachment = File.createTempFile("peppy", ".bin").apply { writeBytes(ByteArray(64)); deleteOnExit() }
        val (command, _) = queueMms(client, "", listOf("+15551234567"), attachment, "application/octet-stream")
        var current = routes
        val carrier = FakeMmsCarrier()
        MmsPduComposer.afterPartSizeReadForTest = { current = SimRoutes.current(defaultSmsSubscriptionId = 4) }
        try {
            MmsDispatcher(context, client, carrier, routes, true, true, { generous }, currentRoutes = { current }).dispatch()
        } finally {
            MmsPduComposer.afterPartSizeReadForTest = null
        }

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun invalidMmsShapeStillRefusesWhenEffectAdmissionRemainsOpen() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "group", listOf("+15551234567", "+15557654321"))
        val carrier = FakeMmsCarrier()

        val summary = MmsDispatcher(context, client, carrier, routes, true, true, { generous.copy(maximumRecipients = 1) }).dispatch()

        assertEquals(1, summary.refusedBeforeCarrier)
        assertTrue(carrier.calls.isEmpty())
        assertEquals("FailedBeforeSubmission", client.beginSendAttempt(command).existingSendState)
    }

    @Test
    fun mmsBlockedOnTheCarrierOnlyProofIsReportedSoTheLinkIsAsked() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "group hello", listOf("+15551234567", "+15557654321"))
        // A link that was linked and is now unavailable blocks carrier work until it proves the target.
        client.recordRcsLinkLifecycle(NativeRcsLinkState.LINKED, true, true, true, 1_000L, 1_000L)
        client.recordRcsLinkLifecycle(NativeRcsLinkState.UNAVAILABLE, false, false, false, 2_000L, 2_000L)
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier).dispatch()

        assertEquals(summary.toString(), 1, summary.carrierOnlyProofBlocked)
        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE, client.beginSendAttempt(command).state)
    }

    @Test
    fun staleSimConsumesNoPermit() {
        val client = enrollAndUnlock()
        val (id, _) = queueMms(client, "sim", listOf("+15551234567", "+15557654321"))
        dispatcher(client, FakeMmsCarrier(), current = emptyList()).dispatch()
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(id).state)
    }

    @Test
    fun missingMediaAndIoConsumeNoPermit() {
        val client = enrollAndUnlock()
        val image = File.createTempFile("missing", ".png").apply { writeBytes(byteArrayOf(1)); deleteOnExit() }
        val (missing, _) = queueMms(client, "", listOf("+15551234567"), image, installMedia = false)
        dispatcher(client, FakeMmsCarrier()).dispatch()
        assertEquals(NativePermitState.MEDIA_UNAVAILABLE, client.beginSendAttempt(missing).state)

        val (io, _) = queueMms(client, "io", listOf("+15551234567", "+15557654321"))
        val pduDirectory = File(context.filesDir, "mms-pdu").apply { deleteRecursively(); writeText("not a directory") }
        try {
            dispatcher(client, FakeMmsCarrier()).dispatch()
            assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(io).state)
        } finally {
            pduDirectory.delete()
            pduDirectory.mkdirs()
        }
    }

    @Test
    fun laterCommandsInAThreadWaitBehindEarlierTransientMms() {
        val client = enrollAndUnlock()
        val image = File.createTempFile("missing", ".png").apply { writeBytes(byteArrayOf(1)); deleteOnExit() }
        val (first, _) = queueMms(client, "", listOf("+15551234567"), image, installMedia = false)
        val (later, _) = queueMms(client, "later", listOf("+15551234567"), picture())
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier).dispatch()

        assertTrue(summary.waiting >= 2)
        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.MEDIA_UNAVAILABLE, client.beginSendAttempt(first).state)
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(later).state)
    }

    @Test
    fun callbackRegistrationWaitBlocksLaterSameThreadMms() {
        val client = enrollAndUnlock()
        val (first, _) = queueMms(client, "first", listOf("+15551234567"), picture())
        val (later, _) = queueMms(client, "later", listOf("+15551234567"), picture())
        val callbacks = MmsCallbackStore(context)
        assertTrue(callbacks.register(first))
        val carrier = FakeMmsCarrier()

        val summary = MmsDispatcher(context, client, carrier, routes, true, true, { generous }, callbacks).dispatch()

        assertTrue(summary.waiting >= 2)
        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(later).state)
    }

    @Test
    fun sizeFailureMakesNoCarrierCallAndClosesPlaintext() {
        val client = enrollAndUnlock()
        val image = File.createTempFile("oversized", ".png").apply { writeBytes(ByteArray(128)); deleteOnExit() }
        val (tooLarge, attachmentId) = queueMms(client, "", listOf("+15551234567"), image)
        val probe = client.openNativePlaintextFile(checkNotNull(attachmentId))
        val plaintextDirectory = File(probe.nativePlaintextPath()).parentFile!!
        probe.close()
        val carrier = FakeMmsCarrier()
        dispatcher(client, carrier, cap = generous.copy(maximumPduBytes = 10)).dispatch()
        assertTrue(carrier.calls.isEmpty())
        assertEquals("FailedBeforeSubmission", client.beginSendAttempt(tooLarge).existingSendState)
        assertFalse("a refused compose closes every plaintext handle", plaintextDirectory.listFiles()?.any() == true)

    }

    @Test
    fun oversizedJpegIsFittedBeforeTakingTheCarrierPermit() {
        val client = enrollAndUnlock()
        val image = File.createTempFile("oversized", ".jpg").apply {
            val bitmap = Bitmap.createBitmap(1200, 1200, Bitmap.Config.ARGB_8888)
            for (y in 0 until bitmap.height) for (x in 0 until bitmap.width) bitmap.setPixel(x, y, (x * 31) xor (y * 17))
            outputStream().use { bitmap.compress(Bitmap.CompressFormat.JPEG, 100, it) }
            bitmap.recycle()
            deleteOnExit()
        }
        val (command, _) = queueMms(client, "", listOf("+15551234567"), image, mediaType = "image/jpeg")
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier, cap = generous.copy(maximumPduBytes = 50L * 1024)).dispatch()

        assertEquals(summary.toString(), 1, summary.submitted)
        assertEquals(1, carrier.calls.size)
        assertEquals("SubmittedToOs", client.beginSendAttempt(command).existingSendState)
    }

    /** Reads [readBody] before admission and admits [admittedBody], as core does when a reply quote changes the body. */
    private fun carrierBody(client: NativeClient, readBody: String, admittedBody: String = readBody): NativeClientInterface = object : NativeClientInterface by client {
        override fun carrierSendBody(commandId: String) = readBody
        override fun beginSendAttempt(commandId: String): NativePermit {
            val permit = client.beginSendAttempt(commandId)
            val command = permit.command ?: return permit
            return permit.copy(command = command.copy(message = command.message.copy(body = admittedBody)))
        }
    }

    @Test
    fun dispatchedPduCarriesTheCarrierBodyNotTheStoredBody() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "stored reply", listOf("+15551234567", "+15557654321"))
        val carrier = FakeMmsCarrier()

        val summary = MmsDispatcher(context, carrierBody(client, "quoted excerpt admitted reply"), carrier, routes, true, true, { generous }).dispatch()

        assertEquals(summary.toString(), 1, summary.submitted)
        val pdu = File(context.filesDir, "mms-pdu/$command.pdu").readBytes().toString(Charsets.ISO_8859_1)
        assertTrue(pdu.contains("quoted excerpt admitted reply"))
        assertFalse(pdu.contains("stored reply"))
        assertEquals("SubmittedToOs", client.beginSendAttempt(command).existingSendState)
    }

    @Test
    fun carrierBodyThatPushesThePduOverTheLimitIsAKnownPreSubmissionFailure() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "a".repeat(100), listOf("+15551234567", "+15557654321"))
        val carrier = FakeMmsCarrier()
        val cap = generous.copy(maximumPduBytes = 1_000)

        val summary = MmsDispatcher(context, carrierBody(client, "b".repeat(2_000)), carrier, routes, true, true, { cap }).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.refusedBeforeCarrier)
        assertEquals("FailedBeforeSubmission", client.beginSendAttempt(command).existingSendState)
        assertFalse(File(context.filesDir, "mms-pdu/$command.pdu").exists())
    }

    @Test
    fun permitBodyChangedAfterThePduWasComposedDeletesThePduAndMakesNoCarrierCall() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "stored reply", listOf("+15551234567", "+15557654321"))
        val carrier = FakeMmsCarrier()

        val summary = MmsDispatcher(context, carrierBody(client, readBody = "stored reply", admittedBody = "quoted stored reply"), carrier, routes, true, true, { generous }).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.refusedBeforeCarrier)
        assertEquals("FailedBeforeSubmission", client.beginSendAttempt(command).existingSendState)
        assertFalse(File(context.filesDir, "mms-pdu/$command.pdu").exists())
    }

    @Test
    fun unreadableCarrierBodyLeavesTheMmsCommandPendingWithoutAPermit() {
        val client = enrollAndUnlock()
        val (command, _) = queueMms(client, "hello", listOf("+15551234567", "+15557654321"))
        val unreadable = object : NativeClientInterface by client {
            override fun carrierSendBody(commandId: String): String = throw MobileBindingsException.Database()
        }
        val carrier = FakeMmsCarrier()

        val summary = MmsDispatcher(context, unreadable, carrier, routes, true, true, { generous }).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.waiting)
        assertEquals(NativePermitState.PERMIT, client.beginSendAttempt(command).state)
    }

    @Test
    fun unknownCarrierFailureDoesNotResend() {
        val client = enrollAndUnlock()
        val (unknown, _) = queueMms(client, "unknown", listOf("+15551234567", "+15557654321"))
        val summary = dispatcher(client, FakeMmsCarrier(IllegalStateException("radio"))).dispatch()
        assertEquals(summary.toString(), NativePermitState.ALREADY_ATTEMPTED, client.beginSendAttempt(unknown).state)
        assertEquals("AttemptRecorded", client.beginSendAttempt(unknown).existingSendState)
        val restartedCarrier = FakeMmsCarrier()
        dispatcher(client, restartedCarrier).dispatch()
        assertTrue(restartedCarrier.calls.isEmpty())
    }

    /** A JPEG larger than the fit threshold, so every send with a 50 KB limit needs a fit preparation. */
    private fun largeJpeg(): File = File.createTempFile("large", ".jpg").apply { writeBytes(ByteArray(100 * 1024)); deleteOnExit() }

    private fun fittingDispatcher(client: NativeClient, carrier: MmsCarrier, encoder: (File, Int, Int, File) -> File) =
        MmsDispatcher(context, client, carrier, routes, true, true, { generous.copy(maximumPduBytes = 50L * 1024) }, fitEncoder = encoder)

    @Test
    fun fitSavedBeforeAFailedFinalWriteAsksForAnotherPass() {
        val client = enrollAndUnlock()
        queueMms(client, "", listOf("+15551234567"), largeJpeg(), mediaType = "image/jpeg")
        queueMms(client, "", listOf("+15557654321"), largeJpeg(), mediaType = "image/jpeg")
        val carrier = FakeMmsCarrier()
        val encoder = { _: File, _: Int, _: Int, destination: File ->
            destination.writeBytes(ByteArray(500))
            // A directory at <commandId>.pdu makes the final write fail after the fit has been saved.
            File(context.filesDir, "mms-pdu/${destination.parentFile!!.name}.pdu").mkdirs()
            destination
        }

        val summary = fittingDispatcher(client, carrier, encoder).dispatch(limit = 1)

        assertTrue(carrier.calls.isEmpty())
        assertEquals(0, summary.submitted + summary.refusedBeforeCarrier)
        assertTrue("the saved fit is reusable by the next pass", summary.moreRemaining)
    }

    @Test
    fun exhaustedTransientFitsWithNothingDurableDoNotAskForAnotherPass() {
        val client = enrollAndUnlock()
        queueMms(client, "", listOf("+15551234567"), largeJpeg(), mediaType = "image/jpeg")
        queueMms(client, "", listOf("+15557654321"), largeJpeg(), mediaType = "image/jpeg")
        val carrier = FakeMmsCarrier()
        val encoder = { _: File, _: Int, _: Int, _: File -> throw java.io.IOException("encoder unavailable") }

        val summary = fittingDispatcher(client, carrier, encoder).dispatch(limit = 1)

        assertTrue(carrier.calls.isEmpty())
        assertEquals(0, summary.submitted)
        assertEquals(0, summary.refusedBeforeCarrier)
        assertFalse("transient fits delete their work; repeating them gains nothing", summary.moreRemaining)
    }

    @Test
    fun permitBudgetStillAsksForAnotherPassWhenMoreCommandsRemain() {
        val client = enrollAndUnlock()
        queueMms(client, "first", listOf("+15551234567", "+15557654321"))
        queueMms(client, "second", listOf("+15551112222", "+15553334444"))
        val carrier = FakeMmsCarrier()

        val summary = dispatcher(client, carrier).dispatch(limit = 1)

        assertEquals(1, summary.submitted)
        assertTrue(summary.moreRemaining)
    }
}
