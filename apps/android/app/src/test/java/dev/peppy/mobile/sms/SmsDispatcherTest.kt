package dev.peppy.mobile.sms

import android.app.PendingIntent
import dev.peppy.mobile.SmsStatusReceiver
import dev.peppy.mobile.CarrierDispatchPass
import dev.peppy.mobile.RcsSendWake
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.SharedVault
import dev.peppy.mobile.gateway.nextTestRecipient
import dev.peppy.mobile.granted
import dev.peppy.mobile.telephony.SimRoute
import dev.peppy.mobile.telephony.SimRoutes
import org.junit.Assert.*
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativePermit
import uniffi.peppy_mobile_bindings.NativePermitState


/** Records carrier calls; can be told to throw like SmsManager does. */
class FakeCarrier(
    private val partSize: Int = 10,
    var failure: RuntimeException? = null,
    var onDivide: (() -> Unit)? = null,
    var onSend: (() -> Unit)? = null,
) : SmsCarrier {
    data class Call(val subscriptionId: Int, val destination: String, val parts: List<String>, val sent: List<PendingIntent>, val delivered: List<PendingIntent>)

    val calls = mutableListOf<Call>()

    override fun divide(subscriptionId: Int, body: String) = body.chunked(partSize).also { onDivide?.invoke() }

    override fun send(subscriptionId: Int, destination: String, parts: List<String>, sent: List<PendingIntent>, delivered: List<PendingIntent>) {
        failure?.let { throw it }
        calls += Call(subscriptionId, destination, parts, sent, delivered)
        onSend?.invoke()
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class SmsDispatcherTest : GatewayTestBase() {
    private val routes = SimRoutes.current(defaultSmsSubscriptionId = 3)
    private val route = SimRoutes.routeId(3)

    private fun dispatcher(client: NativeClient, carrier: SmsCarrier, granted: Boolean = true, current: List<SimRoute> = routes) =
        SmsDispatcher(context, client, carrier, current, granted)

    private fun permitState(client: NativeClient, commandId: String) = client.beginSendAttempt(commandId)

    @Test
    fun missingSendPermissionMakesNoCarrierCallAndConsumesNoPermit() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "hello")
        val carrier = FakeCarrier()
        dispatcher(client, carrier, granted = false).dispatch()
        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.PERMIT, permitState(client, command).state)
    }

    @Test
    fun missingPermissionIsReportedAsOneContentFreeWait() {
        val client = enrollAndUnlock()
        queueCommand(client, route, "private body")
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, records::add) {
            dispatcher(client, FakeCarrier(), granted = false).dispatch()
        }
        assertEquals(2, records.size)
        assertTrue(records[0].contains("event=35"))
        assertTrue(records[1].contains("event=36"))
        assertTrue(records[1].contains(" 29=1"))
        assertTrue(records.none { it.contains("private") })
    }

    @Test
    fun interruptedDispatchRecordsCompletedSubmissions() {
        val client = enrollAndUnlock()
        queueCommand(client, route, "first")
        val second = queueCommand(client, route, "second")
        val failing = object : NativeClientInterface by client {
            override fun pendingCommandAttachmentCount(commandId: String): ULong {
                if (commandId == second) throw MobileBindingsException.Database()
                return client.pendingCommandAttachmentCount(commandId)
            }
        }
        val records = mutableListOf<String>()
        try {
            SyncDiagnostics.withTestConfiguration(true, { 1L }, { 1L }, records::add) {
                SmsDispatcher(context, failing, FakeCarrier(), routes, true).dispatch()
            }
            fail("expected database error")
        } catch (_: MobileBindingsException.Database) {
            assertTrue(records.single().contains(" 97=1"))
        }
    }

    @Test fun `only carrier proof unavailable is counted as a proof blocked wait`() {
        assertTrue(isCarrierOnlyProofBlocked(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE))
        assertFalse(isCarrierOnlyProofBlocked(NativePermitState.MAPPING_UNPROVEN))
        assertFalse(isCarrierOnlyProofBlocked(NativePermitState.ROUTE_UNAVAILABLE))
    }

    @Test
    fun proofBlockedIdsIncludeNormalAndRefusalPermitRequests() {
        val client = enrollAndUnlock()
        val normal = queueCommand(client, route, "normal")
        val invalid = queueCommand(client, route, "x".repeat(256))
        val blocked = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String) =
                NativePermit(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE, null, null)
        }

        val summary = SmsDispatcher(context, blocked, FakeCarrier(partSize = 1), routes, true).dispatch()

        assertEquals(setOf(normal, invalid), summary.proofBlockedCommandIds)
        assertEquals(2, summary.carrierOnlyProofBlocked)
        assertEquals(2, summary.waiting)

        val other = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String) =
                NativePermit(NativePermitState.MAPPING_UNPROVEN, null, null)
        }
        val otherSummary = SmsDispatcher(context, other, FakeCarrier(partSize = 1), routes, true).dispatch()
        assertTrue(otherSummary.proofBlockedCommandIds.isEmpty())
        assertEquals(0, otherSummary.carrierOnlyProofBlocked)

        val sink = object : LinkedHashSet<String>() {
            var additions = 0
            override fun add(element: String): Boolean { additions++; return super.add(element) }
        }
        val normalSummary = SmsDispatcher(context, blocked, FakeCarrier(partSize = 1), routes, true).dispatch(proofBlockedSink = sink)
        assertEquals(setOf(normal, invalid), sink)
        assertEquals(sink, normalSummary.proofBlockedCommandIds)
        assertEquals(2, sink.additions)
        sink.clear()
        SmsDispatcher(context, other, FakeCarrier(partSize = 1), routes, true).dispatch(proofBlockedSink = sink)
        assertTrue(sink.isEmpty())
        assertEquals(2, sink.additions)
    }

    @Test
    fun ruleHeldPermitWaitsWithoutRefusalProofBlockOrCarrierCall() {
        val client = enrollAndUnlock()
        val held = queueCommand(client, route, "held")
        queueCommand(client, route, "second")
        val ruleHeld = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String) =
                if (commandId == held) NativePermit(NativePermitState.RULE_HELD, null, null) else client.beginSendAttempt(commandId)
        }
        val carrier = FakeCarrier(partSize = 1)
        val proofSink = mutableSetOf<String>()

        val summary = SmsDispatcher(context, ruleHeld, carrier, routes, true).dispatch(proofBlockedSink = proofSink)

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
        val first = queueCommand(client, route, "first")
        queueCommand(client, route, "second")
        val failure = MobileBindingsException.Database()
        var attempts = 0
        val blocked = object : NativeClientInterface by client {
            override fun beginSendAttempt(commandId: String): NativePermit {
                if (++attempts == 2) throw failure
                return NativePermit(NativePermitState.CARRIER_ONLY_PROOF_UNAVAILABLE, null, null)
            }
        }
        val pass = CarrierDispatchPass()
        val wakes = mutableListOf<Set<String>>()
        RcsSendWake.proofBlockedListener = { wakes += it.toSet() }
        try {
            try {
                pass.dispatch({ DispatchSummary(0, 0, 0, false) }, {
                    SmsDispatcher(context, blocked, FakeCarrier(), routes, true).dispatch(proofBlockedSink = pass.proofBlocked)
                })
                fail("expected database error")
            } catch (error: MobileBindingsException.Database) {
                assertSame(failure, error)
            }
            pass.notifyWakes(false)
            assertEquals(listOf(setOf(first)), wakes)
        } finally { RcsSendWake.proofBlockedListener = null }
    }

    @Test
    fun staleOrUnknownSimRouteMakesNoCarrierCallAndConsumesNoPermit() {
        val client = enrollAndUnlock()
        val stale = queueCommand(client, SimRoutes.routeId(2), "to a removed SIM")
        val foreign = queueCommand(client, "sim-1", "simulator-style route")
        val carrier = FakeCarrier()
        val summary = dispatcher(client, carrier).dispatch()
        assertTrue(carrier.calls.isEmpty())
        assertEquals(2, summary.waiting)
        assertEquals(NativePermitState.PERMIT, permitState(client, stale).state)
        assertEquals(NativePermitState.PERMIT, permitState(client, foreign).state)
        // No SIM at all (default SMS subscription invalid) also yields no carrier call.
        val noSim = queueCommand(client, route, "no SIM")
        dispatcher(client, carrier, current = SimRoutes.current(defaultSmsSubscriptionId = -1)).dispatch()
        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.PERMIT, permitState(client, noSim).state)
    }

    @Test
    fun mmsCommandIsNeverConvertedToSms() {
        val client = enrollAndUnlock()
        val desktop = SharedVault.desktop
        val image = java.io.File.createTempFile("peppy", ".png").apply { writeBytes(ByteArray(64) { it.toByte() }); deleteOnExit() }
        val attachment = desktop.prepareAttachment(image.path, "image/png", "photo.png")
        val draft = desktop.createComposeDraft(null)
        val routeJson = org.json.JSONObject().put("gateway_device_id", deviceId).put("subscription_id", route).toString()
        val saved = desktop.saveComposeDraft(
            draft.draftId, draft.revision,
            uniffi.peppy_mobile_bindings.NativeComposeDraftUpdate("caption", listOf("+15551234567"), listOf(attachment.attachmentId), routeJson),
        )
        val queued = desktop.sendComposeDraft(saved.draftId, saved.revision)
        desktop.markAttachmentUploaded(attachment.attachmentId, java.util.UUID.randomUUID().toString())
        val wire = desktop.pendingOutboxJson().single { org.json.JSONObject(it).getString("envelope_id") == queued.envelopeId }
        desktop.ackOutbox(queued.envelopeId)
        client.ingestRaw(wire.toByteArray(), "1")
        client.applyPending(50uL)

        val carrier = FakeCarrier()
        dispatcher(client, carrier).dispatch()
        assertTrue("an MMS command must never be sent as text-only SMS", carrier.calls.isEmpty())
        assertEquals(NativePermitState.MEDIA_UNAVAILABLE, permitState(client, queued.commandId).state)
    }


    @Test
    fun explicitTextOnlyMmsIsNotDowngradedToSmsAndKeepsItsPermit() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "group text", listOf("+15551234567", "+15557654321"))
        assertEquals("mms", client.pendingCommands().single { it.commandId == command }.message.transport)
        val carrier = FakeCarrier()

        dispatcher(client, carrier).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(NativePermitState.PERMIT, permitState(client, command).state)
    }

    @Test
    fun permanentlyInvalidShapeIsTerminalWithoutAnyOsCall() {
        val client = enrollAndUnlock()
        val tooLong = queueCommand(client, route, "x".repeat(2_600)) // 260 parts at 10 chars each
        val carrier = FakeCarrier(partSize = 10)
        val summary = dispatcher(client, carrier).dispatch()
        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.refusedBeforeCarrier)
        assertEquals("FailedBeforeSubmission", permitState(client, tooLong).existingSendState)
    }

    @Test
    fun stoppedDuringAttachmentLookupDoesNotIssueAnInvalidShapeRefusalPermit() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "valid core command")
        val stopped = AtomicBoolean(false)
        val stoppingClient = object : NativeClientInterface by client {
            override fun pendingCommands() = client.pendingCommands().map { pending ->
                if (pending.commandId == command) {
                    pending.copy(message = pending.message.copy(recipients = emptyList()))
                } else {
                    pending
                }
            }

            override fun pendingCommandAttachmentCount(commandId: String): ULong {
                stopped.set(true)
                return client.pendingCommandAttachmentCount(commandId)
            }
        }
        val carrier = FakeCarrier()

        SmsDispatcher(context, stoppingClient, carrier, routes, true, mayIssueEffect = { !stopped.get() }).dispatch()

        assertEquals(listOf(command), client.pendingCommands().map { it.commandId })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun routeChangeDuringDivisionDoesNotIssuePermitOrReroute() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "hello")
        var current = routes
        val carrier = FakeCarrier(onDivide = { current = SimRoutes.current(defaultSmsSubscriptionId = 4) })

        SmsDispatcher(context, client, carrier, routes, true, currentRoutes = { current }).dispatch()

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun routeChangeBeforeTooManyPartsRefusalLeavesTheCommandPending() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "x".repeat(256))
        var current = routes
        val carrier = FakeCarrier(partSize = 1, onDivide = { current = SimRoutes.current(defaultSmsSubscriptionId = 4) })

        SmsDispatcher(context, client, carrier, routes, true, currentRoutes = { current }).dispatch()

        assertTrue(client.pendingCommands().any { it.commandId == command })
        assertTrue(carrier.calls.isEmpty())
    }

    @Test
    fun stopAfterFirstCarrierSubmissionPreventsASecondPermit() {
        val client = enrollAndUnlock()
        val firstRecipient = nextTestRecipient()
        val secondRecipient = nextTestRecipient()
        val commandsByRecipient = mapOf(
            firstRecipient to queueCommand(client, route, "first", listOf(firstRecipient)),
            secondRecipient to queueCommand(client, route, "second", listOf(secondRecipient)),
        )
        val stopped = AtomicBoolean(false)
        val carrier = FakeCarrier(onSend = { stopped.set(true) })

        val summary = SmsDispatcher(context, client, carrier, routes, true, mayIssueEffect = { !stopped.get() }).dispatch()

        assertEquals(1, summary.submitted)
        val submittedCommand = commandsByRecipient.getValue(carrier.calls.single().destination)
        assertEquals("SubmittedToOs", permitState(client, submittedCommand).existingSendState)
        assertEquals(
            commandsByRecipient.values.toSet() - submittedCommand,
            client.pendingCommands().map { it.commandId }.toSet(),
        )
    }

    @Test
    fun moreThanTheBudgetSchedulesAnotherPass() {
        val client = enrollAndUnlock()
        repeat(SmsDispatcher.MAX_COMMANDS_PER_RUN + 1) { queueCommand(client, route, "bulk $it") }
        val carrier = FakeCarrier()
        val first = dispatcher(client, carrier).dispatch()
        assertEquals(SmsDispatcher.MAX_COMMANDS_PER_RUN, first.submitted)
        assertTrue(first.moreRemaining)
        val second = dispatcher(client, carrier).dispatch()
        assertEquals(1, second.submitted)
        assertFalse(second.moreRemaining)
        assertEquals(SmsDispatcher.MAX_COMMANDS_PER_RUN + 1, carrier.calls.size)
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
    fun smsSendsThePartsOfTheCarrierBodyNotTheStoredBody() {
        val client = enrollAndUnlock()
        val recipient = nextTestRecipient()
        val command = queueCommand(client, route, "reply", listOf(recipient))
        val quoted = "\"quoted excerpt\"\nreply" // 22 characters: three 10-character parts
        val carrier = FakeCarrier(partSize = 10)

        val summary = SmsDispatcher(context, carrierBody(client, quoted), carrier, routes, true).dispatch()

        assertEquals(1, summary.submitted)
        val call = carrier.calls.single()
        assertEquals(quoted.chunked(10), call.parts)
        assertEquals(3, call.sent.size)
        val identities = (call.sent + call.delivered).map { CallbackIdentity.parse(shadowOf(it).savedIntent.data)!! }
        assertTrue(identities.all { it.commandId == command && it.parts == 3 })
        assertEquals("SubmittedToOs", permitState(client, command).existingSendState)
    }

    @Test
    fun permitBodyChangedAfterTheCarrierBodyWasReadIsAKnownPreSubmissionFailure() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "stored")
        val carrier = FakeCarrier()

        val summary = SmsDispatcher(context, carrierBody(client, readBody = "stored", admittedBody = "quoted stored"), carrier, routes, true).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.refusedBeforeCarrier)
        assertEquals("FailedBeforeSubmission", permitState(client, command).existingSendState)
    }

    @Test
    fun carrierBodyOverThePartLimitIsRefusedBeforeAdmission() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "stored")
        val carrier = FakeCarrier(partSize = 1)

        val summary = SmsDispatcher(context, carrierBody(client, "x".repeat(CallbackIdentity.MAX_PARTS + 1)), carrier, routes, true).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.refusedBeforeCarrier)
        assertEquals("FailedBeforeSubmission", permitState(client, command).existingSendState)
    }

    @Test
    fun unreadableCarrierBodyLeavesTheCommandPendingWithoutAPermit() {
        val client = enrollAndUnlock()
        val command = queueCommand(client, route, "hello")
        val unreadable = object : NativeClientInterface by client {
            override fun carrierSendBody(commandId: String): String = throw MobileBindingsException.Database()
        }
        val carrier = FakeCarrier()

        val summary = SmsDispatcher(context, unreadable, carrier, routes, true).dispatch()

        assertTrue(carrier.calls.isEmpty())
        assertEquals(1, summary.waiting)
        assertEquals(NativePermitState.PERMIT, permitState(client, command).state)
    }

    @Test
    fun permittedCommandIsSentExactlyOnceWithUniqueCallbackIntents() {
        val client = enrollAndUnlock()
        val recipient = nextTestRecipient()
        val command = queueCommand(client, route, "a multipart body that spans parts", listOf(recipient))
        val carrier = FakeCarrier(partSize = 10)
        assertEquals(1, dispatcher(client, carrier).dispatch().submitted)
        val call = carrier.calls.single()
        assertEquals(3, call.subscriptionId)
        assertEquals(recipient, call.destination)
        assertEquals(4, call.parts.size)

        val all = call.sent + call.delivered
        val intents = all.map { shadowOf(it).savedIntent }
        assertEquals("every callback has its own PendingIntent identity", all.size, all.toSet().size)
        for (i in intents.indices) for (j in intents.indices) if (i != j) assertFalse(intents[i].filterEquals(intents[j]))
        val identities = intents.map { CallbackIdentity.parse(it.data)!! }
        assertEquals(call.parts.indices.toList(), identities.filter { it.kind == CallbackKind.SENT }.map { it.part })
        assertTrue(identities.all { it.commandId == command && it.parts == 4 })
        assertTrue(all.all { shadowOf(it).isBroadcast })
        assertEquals(SmsStatusReceiver::class.java.name, intents.first().component?.className)

        assertEquals("SubmittedToOs", permitState(client, command).existingSendState)
        dispatcher(client, carrier).dispatch()
        assertEquals("no resend after the permit is consumed", 1, carrier.calls.size)
    }

    @Test
    fun synchronousPlatformRefusalIsFailedBeforeSubmissionButUnknownErrorsMakeNoClaim() {
        val client = enrollAndUnlock()
        val refused = queueCommand(client, route, "refused")
        dispatcher(client, FakeCarrier(failure = SecurityException("revoked"))).dispatch()
        assertEquals("FailedBeforeSubmission", permitState(client, refused).existingSendState)

        val unknown = queueCommand(client, route, "unknown")
        dispatcher(client, FakeCarrier(failure = IllegalStateException("radio"))).dispatch()
        assertEquals(NativePermitState.ALREADY_ATTEMPTED, permitState(client, unknown).state)
        assertEquals("AttemptRecorded", permitState(client, unknown).existingSendState)
    }

    @Test
    fun helperDefaultRecipientIsolatesConversationsAfterMms() {
        val client = enrollAndUnlock()
        queueMmsWithImage(client, "+15551234567")
        val text = queueCommand(client, route, "plain text after MMS")
        assertEquals("sms", client.pendingCommands().single { it.commandId == text }.message.transport)
    }

    /** Creates an MMS (attachment) to [recipient] on the shared desktop client and ingests it into [client]. */
    private fun queueMmsWithImage(client: NativeClient, recipient: String): String {
        val desktop = SharedVault.desktop
        val image = java.io.File.createTempFile("peppy", ".png").apply { writeBytes(ByteArray(64) { it.toByte() }); deleteOnExit() }
        val attachment = desktop.prepareAttachment(image.path, "image/png", "photo.png")
        val draft = desktop.createComposeDraft(null)
        val routeJson = org.json.JSONObject().put("gateway_device_id", deviceId).put("subscription_id", route).toString()
        val saved = desktop.saveComposeDraft(
            draft.draftId, draft.revision,
            uniffi.peppy_mobile_bindings.NativeComposeDraftUpdate("caption", listOf(recipient), listOf(attachment.attachmentId), routeJson),
        )
        val queued = desktop.sendComposeDraft(saved.draftId, saved.revision)
        desktop.markAttachmentUploaded(attachment.attachmentId, java.util.UUID.randomUUID().toString())
        val wire = desktop.pendingOutboxJson().single { org.json.JSONObject(it).getString("envelope_id") == queued.envelopeId }
        desktop.ackOutbox(queued.envelopeId)
        applyEnvelope(client, wire)
        return queued.commandId
    }
}
