package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.NativeGateway
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerification
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict
import uniffi.peppy_mobile_bindings.NativeRcsTargetDecision
import uniffi.peppy_mobile_bindings.NativeRcsTargetReason
import uniffi.peppy_mobile_bindings.NativeRcsTargetVerdict
import uniffi.peppy_mobile_bindings.gatewayHasPendingRcsMediaCaption
import uniffi.peppy_mobile_bindings.gatewayNextRcsContextTuple
import uniffi.peppy_mobile_bindings.gatewayNextRcsMappingRevision
import uniffi.peppy_mobile_bindings.gatewayPrepareNativeRcsMediaCaptionSend
import uniffi.peppy_mobile_bindings.gatewayPrepareNativeRcsSend
import uniffi.peppy_mobile_bindings.gatewayProvedGroupMemberDigest
import uniffi.peppy_mobile_bindings.gatewayRecordRcsMediaCaptionCommit
import uniffi.peppy_mobile_bindings.gatewayRecordRcsMediaCaptionOutcome
import uniffi.peppy_mobile_bindings.gatewayRecordRcsOutcomeUnknown
import uniffi.peppy_mobile_bindings.gatewayVerifyRcsGroupRoute

class RcsNativeCoreAdapterTest {
    @Test fun `mapping verdict records refusal and distinguishes retired commands`() {
        val records = mutableListOf<String>()
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeMappingVerification.RetiredRefused, recordedMappingVerdict(NativeRcsMappingVerdict(NativeRcsMappingVerification.REFUSED, "mapping_conflict", true)))
            assertEquals(RcsNativeMappingVerification.Refused, recordedMappingVerdict(NativeRcsMappingVerdict(NativeRcsMappingVerification.REFUSED, null, false)))
            assertEquals(RcsNativeMappingVerification.Mapped, recordedMappingVerdict(NativeRcsMappingVerdict(NativeRcsMappingVerification.MAPPED, null, true)))
        }
        assertEquals(listOf("event=27 session=1 timestamp_ms=10 trace=0 29=219"), records)
    }
    @Test fun `carrier route verification forwards exact values and rejects a closed lease`() {
        val port = FakePort()
        val lease = lease(port)
        assertTrue(lease.verifyGroupCarrierRoute("command", " { route } "))
        assertEquals(Triple("command", " { route } ", 101L), port.carrierRoute)
        lease.close()
        assertTrue(runCatching { lease.verifyGroupCarrierRoute("command", "route") }.isFailure)
    }

    @Test fun `unidentified target reasons record appended codes`() {
        val records = mutableListOf<String>()
        val reasons = listOf("unidentified_record", "unidentified_match").map { NativeRcsTargetReason("target", it) }
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeTarget.Unknown, recordedTarget(NativeRcsTargetVerdict(NativeRcsTargetDecision.Unknown, reasons)))
        }
        assertEquals((379L..380L).map { "event=27 session=1 timestamp_ms=10 trace=0 29=$it" }, records)
    }
    @Test fun `target verdict records every fixed reason and preserves the decision`() {
        val codes = listOf(
            "route_unavailable", "snapshot_malformed", "snapshot_binding", "region_unavailable",
            "recipient_invalid", "recipient_not_indexed", "record_invalid", "record_unknown",
            "record_target_capable_unknown", "ambiguous", "unsupported_short_code", "unsupported_own_number",
            "facts_inconsistent", "go_unknown", "type_unknown", "status_unknown", "self_unconfirmed",
            "peer_count_mismatch", "eligible_not_phone",
        )
        val reasons = codes.mapIndexed { index, code -> NativeRcsTargetReason(if (index < 12) "target" else "target_record", code) }
        val records = mutableListOf<String>()
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeTarget.Unknown, recordedTarget(NativeRcsTargetVerdict(NativeRcsTargetDecision.Unknown, reasons)))
            assertEquals(RcsNativeTarget.CarrierOnly, recordedTarget(NativeRcsTargetVerdict(NativeRcsTargetDecision.NotFoundComplete, emptyList())))
            assertEquals(RcsNativeTarget.Found("google", "token"), recordedTarget(NativeRcsTargetVerdict(NativeRcsTargetDecision.Found("google", "token"), emptyList())))
        }
        assertEquals((342L..360L).map { "event=27 session=1 timestamp_ms=10 trace=0 29=$it" }, records)
    }

    @Test fun `a send verification forwards the command and the opaque observation`() {
        val port = FakePort()

        lease(port).verifySendMapping("command", " { opaque } ")

        assertEquals(listOf(Triple("command", " { opaque } ", 101L)), port.sendVerified)
    }

    @Test fun `forwards opaque input and exact unsigned tuple values`() {
        val port = FakePort()
        val lease = lease(port)
        val tuple = lease.nextContextTuple("run", ULong.MAX_VALUE, 9u, "pairing")
        assertEquals(RcsNativeContextTuple(ULong.MAX_VALUE, 9u, 11u), tuple)
        lease.verifyMapping(" { opaque } ")
        lease.classifyTarget("conversation", "recipient", " [ snapshot ] ")
        assertEquals(" { opaque } ", port.observation)
        assertEquals(" [ snapshot ] ", port.snapshot)
        assertEquals(listOf(101L, 102L), port.nowValues)
    }

    @Test fun `not found complete maps to carrier only`() {
        assertEquals(RcsNativeMappingVerification.Mapped, nativeRcsMappingVerification(NativeRcsMappingVerification.MAPPED))
        assertEquals(RcsNativeMappingVerification.GoogleConversationAmbiguous, nativeRcsMappingVerification(NativeRcsMappingVerification.GOOGLE_CONVERSATION_AMBIGUOUS))
        assertEquals(RcsNativeMappingVerification.Refused, nativeRcsMappingVerification(NativeRcsMappingVerification.REFUSED))
        assertEquals(RcsNativeTarget.Found("google", "token"), nativeRcsTarget(NativeRcsTargetDecision.Found("google", "token")))
        assertEquals(RcsNativeTarget.Ambiguous, nativeRcsTarget(NativeRcsTargetDecision.Ambiguous))
        assertEquals(RcsNativeTarget.Unknown, nativeRcsTarget(NativeRcsTargetDecision.Unknown))
        assertEquals(RcsNativeTarget.Unsupported, nativeRcsTarget(NativeRcsTargetDecision.Unsupported))
        assertEquals(RcsNativeTarget.CarrierOnly, nativeRcsTarget(NativeRcsTargetDecision.NotFoundComplete))
    }

    @Test fun `group members changed at begin is a definite refusal, not an unknown outcome`() {
        val preparation = FakePreparation(beginFailure = MobileBindingsException.GroupMembersChanged())
        val wrapped = lease(FakePort(preparation = preparation)).prepare("command", 0)
        assertEquals(RcsNativeBeginResult.MembersChanged, wrapped.begin("observation", 9))
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, wrapped.begin("again", 10))
        assertEquals(1, preparation.beginCalls)
    }

    @Test fun `a phone rule hold at begin is a held result that admits nothing and is never retried`() {
        val preparation = FakePreparation(beginFailure = MobileBindingsException.RuleHeld())
        val port = FakePort(preparation = preparation)
        val lease = lease(port)
        val wrapped = lease.prepare("command", 0)
        assertEquals(RcsNativeBeginResult.RuleHeld, wrapped.begin("observation", 9))
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, wrapped.begin("again", 10))
        assertEquals(1, preparation.beginCalls)
        assertTrue(port.effects.isEmpty())
        assertFalse(lease.recordPreEffectRefusal())
    }

    @Test fun `a phone rule hold at prepare reaches the coordinator as the typed hold`() {
        val port = FakePort(prepareFailure = MobileBindingsException.RuleHeld())
        val failure = runCatching { lease(port).prepare("command", 0) }.exceptionOrNull()
        assertTrue(failure is RcsNativeRuleHeld)
    }

    @Test fun `a phone rule hold at the group route probe reaches the coordinator as the typed hold`() {
        val failure = runCatching { lease(FakePort(verifyRuleHeld = true)).verifyGroupCarrierRoute("command", " { route } ") }.exceptionOrNull()
        assertTrue(failure is RcsNativeRuleHeld)
    }

    @Test fun `group route step passes the exact observation and the lease clock to the port`() {
        val port = FakePort().apply { groupRouteCurrent = false }
        val lease = lease(port)
        assertFalse(lease.verifyGroupRoute(" { route } "))
        assertEquals(" { route } ", port.groupRoute)
        assertEquals(listOf(101L), port.nowValues)
    }

    @Test fun `group re-proof and proved revision pass through the lease with the lease clock`() {
        val port = FakePort().apply { groupVerification = RcsNativeGroupVerification.MembersChanged }
        val lease = lease(port)
        assertEquals(42uL, lease.provedGroupMemberRevision("conversation"))
        assertEquals(RcsNativeGroupVerification.MembersChanged, lease.verifyGroupObservation(" { group } "))
        assertEquals(" { group } ", port.groupObservation)
        assertEquals(listOf(101L), port.nowValues)
    }

    @Test fun `refusal carries the membership flag to the port`() {
        val port = FakePort()
        val lease = lease(port)
        lease.prepare("command", 0).begin("observation", 0) as RcsNativeBeginResult.Committed
        assertTrue(lease.recordPreEffectRefusal(membersChanged = true))
        assertEquals(listOf(true), port.refusalMembersChanged)
    }

    @Test fun `begin failures are unknown after the one native call`() {
        val preparation = FakePreparation(beginFailure = IllegalStateException())
        val lease = lease(FakePort(preparation = preparation))
        val wrapped = lease.prepare("command", 0)
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, wrapped.begin("observation", 9))
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, wrapped.begin("again", 10))
        assertEquals(1, preparation.beginCalls)
    }

    @Test fun `committed IDs fence outcome writes and refusal uses committed IDs`() {
        val port = FakePort()
        val lease = lease(port)
        val begin = lease.prepare("command", 0).begin("observation", 0) as RcsNativeBeginResult.Committed
        assertFalse(lease.recordTransportAcknowledged("other", begin.handle.googleConversationId))
        assertFalse(lease.recordSubmitted(begin.handle.tmpId, "other"))
        assertTrue(lease.recordPreEffectRefusal())
        assertEquals(listOf("refusal:command:tmp:google"), port.effects)
    }

    @Test fun `facts failure closes native preparation once and close fences calls`() {
        val preparation = FakePreparation(factsFailure = IllegalStateException())
        val lease = lease(FakePort(preparation = preparation))
        runCatching { lease.prepare("command", 0) }
        assertEquals(1, preparation.closeCalls)
        lease.close()
        lease.close()
        assertEquals(1, released)
        assertTrue(runCatching { lease.nextMappingRevision("c") }.isFailure)
    }

    @Test fun `closed preparation never invokes native begin`() {
        val preparation = FakePreparation()
        val wrapped = lease(FakePort(preparation = preparation)).prepare("command", 0)
        wrapped.close()
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, wrapped.begin("observation", 0))
        assertEquals(0, preparation.beginCalls)
    }

    @Test fun `mismatched command closes a throwing handle once and never records an outcome`() {
        val committed = FakeCommitted(commandId = "different", closeFailure = IllegalStateException())
        val port = FakePort(preparation = FakePreparation(committed = committed))
        val lease = lease(port)
        val result = lease.prepare("command", 0).begin("observation", 0)
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, result)
        assertEquals(1, committed.closeCalls)
        assertFalse(lease.recordTransportAcknowledged("tmp", "google"))
        assertFalse(lease.recordSubmitted("tmp", "google"))
        assertFalse(lease.recordPreEffectRefusal())
        assertTrue(port.effects.isEmpty())
    }

    @Test fun `exact facts and commit are forwarded and both native handles close once`() {
        val committed = FakeCommitted(commitJson = " { exact commit } ")
        val preparation = FakePreparation(facts = " [ exact facts ] ", committed = committed)
        val wrapped = lease(FakePort(preparation = preparation)).prepare("command", 0)
        assertEquals(" [ exact facts ] ", wrapped.factsJson)
        val result = wrapped.begin("observation", 0) as RcsNativeBeginResult.Committed
        assertEquals(" { exact commit } ", result.handle.exactCommitJson)
        result.handle.close()
        result.handle.close()
        wrapped.close()
        wrapped.close()
        assertEquals(1, committed.closeCalls)
        assertEquals(1, preparation.closeCalls)
    }

    @Test fun `committed getter failure closes its native handle once`() {
        val committed = FakeCommitted(commitFailure = IllegalStateException())
        val result = lease(FakePort(preparation = FakePreparation(committed = committed))).prepare("command", 0).begin("observation", 0)
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, result)
        assertEquals(1, committed.closeCalls)
    }

    @Test fun `successful acknowledgement and submission use admitted command`() {
        val port = FakePort()
        val lease = lease(port)
        val result = lease.prepare("command", 0).begin("observation", 0) as RcsNativeBeginResult.Committed
        assertTrue(lease.recordTransportAcknowledged(result.handle.tmpId, result.handle.googleConversationId))
        assertTrue(lease.recordSubmitted(result.handle.tmpId, result.handle.googleConversationId))
        assertEquals(listOf("ack:command", "submitted:command"), port.effects)
    }

    @Test fun `translated interruption restores the interrupted flag`() {
        val preparation = FakePreparation(beginFailure = InterruptedException())
        val result = lease(FakePort(preparation = preparation)).prepare("command", 0).begin("observation", 0)
        assertEquals(RcsNativeBeginResult.DurabilityUnknown, result)
        assertTrue(Thread.interrupted())
    }

    @Test fun `media caption port routes prepare commit ack refusal and outcome_unknown cleanly`() {
        val ordinary = FakePort()
        val captionEvents = mutableListOf<String>()
        var clockMs = 500L
        val port = GeneratedNativeRcsMediaCaptionPort(
            ordinary = ordinary,
            prepareCaption = { commandId, atMs ->
                captionEvents += "prepare:$commandId:$atMs"
                FakePreparation(facts = "caption-facts", committed = FakeCommitted(commandId = commandId))
            },
            recordCommit = { commandId -> captionEvents += "commit:$commandId" },
            recordOutcome = { commandId, code, atMs -> captionEvents += "outcome:$commandId:$code:$atMs" },
            nowMs = { ++clockMs },
        )
        val lease = NativeRcsCoreLease(port, RcsNativeClock { ++now }, { released++ })
        // Route proofs delegate to the ordinary port.
        assertEquals(RcsNativeMappingVerification.Mapped, lease.verifyMapping("obs"))
        assertEquals("obs", ordinary.observation)

        val prepared = lease.prepare("cmd-1", 0)
        assertEquals("caption-facts", prepared.factsJson)
        val committed = prepared.begin("obs", 0) as RcsNativeBeginResult.Committed
        assertTrue(lease.beforeEffect())
        assertTrue(lease.recordTransportAcknowledged(committed.handle.tmpId, committed.handle.googleConversationId))
        assertTrue(lease.recordSubmitted(committed.handle.tmpId, committed.handle.googleConversationId))
        val unknownLease = NativeRcsCoreLease(port, RcsNativeClock { ++now }, { released++ })
        unknownLease.prepare("cmd-unknown", 0).begin("obs", 0) as RcsNativeBeginResult.Committed
        assertTrue(unknownLease.recordOutcomeUnknown())
        val refusedLease = NativeRcsCoreLease(port, RcsNativeClock { ++now }, { released++ })
        refusedLease.prepare("cmd-refused", 0).begin("obs", 0) as RcsNativeBeginResult.Committed
        assertTrue(refusedLease.recordPreEffectRefusal(membersChanged = false))

        assertEquals(
            listOf(
                "prepare:cmd-1:102",
                "commit:cmd-1",
                "outcome:cmd-1:ok:501",
                "prepare:cmd-unknown:105",
                "outcome:cmd-unknown:outcome_unknown:502",
                "prepare:cmd-refused:107",
                "outcome:cmd-refused:rejected:503",
            ),
            captionEvents,
        )
        assertTrue("ordinary port should not receive caption ledger writes", ordinary.effects.isEmpty())

        // Separate lease verifies members_changed refusal code routing.
        val membersEvents = mutableListOf<String>()
        val membersPort = GeneratedNativeRcsMediaCaptionPort(
            ordinary = FakePort(),
            prepareCaption = { _, _ -> FakePreparation(committed = FakeCommitted(commandId = "cmd-2")) },
            recordCommit = {},
            recordOutcome = { commandId, code, atMs -> membersEvents += "$commandId:$code:$atMs" },
            nowMs = { 777L },
        )
        val membersLease = NativeRcsCoreLease(membersPort, RcsNativeClock { 10L }, {})
        membersLease.prepare("cmd-2", 0).begin("obs", 0) as RcsNativeBeginResult.Committed
        assertTrue(membersLease.recordPreEffectRefusal(membersChanged = true))
        assertEquals(listOf("cmd-2:members_changed:777"), membersEvents)
    }

    private fun lease(port: FakePort): NativeRcsCoreLease = NativeRcsCoreLease(port, RcsNativeClock { ++now }, { released++ })

    private class FakePort(
        private val target: RcsNativeTarget = RcsNativeTarget.Found("google", "token"),
        private val preparation: FakePreparation = FakePreparation(),
        private val prepareFailure: Throwable? = null,
        private val verifyRuleHeld: Boolean = false,
    ) : NativeRcsCorePort {
        var carrierRoute: Triple<String, String, Long>? = null
        override fun verifyGroupCarrierRoute(commandId: String, observationJson: String, nowMs: Long): Boolean {
            if (verifyRuleHeld) throw MobileBindingsException.RuleHeld()
            carrierRoute = Triple(commandId, observationJson, nowMs)
            return true
        }
        var observation = ""
        var snapshot = ""
        val nowValues = mutableListOf<Long>()
        val effects = mutableListOf<String>()
        override fun nextContextTuple(runtimeId: String, runGeneration: ULong, streamEpoch: ULong, pairingEvidenceId: String) = RcsNativeContextTuple(runGeneration, streamEpoch, 11u)
        override fun nextMappingRevision(conversationId: String) = ULong.MAX_VALUE
        override fun verifyMapping(observationJson: String, nowMs: Long): RcsNativeMappingVerification { observation = observationJson; nowValues += nowMs; return RcsNativeMappingVerification.Mapped }
        val sendVerified = mutableListOf<Triple<String, String, Long>>()
        override fun verifySendMapping(commandId: String, observationJson: String, nowMs: Long): RcsNativeMappingVerification { sendVerified += Triple(commandId, observationJson, nowMs); return RcsNativeMappingVerification.Mapped }
        override fun classifyTarget(conversationId: String, recipient: String, snapshotJson: String, nowMs: Long): RcsNativeTarget { snapshot = snapshotJson; nowValues += nowMs; return target }
        override fun prepare(commandId: String, nowMs: Long): NativeRcsPreparationPort {
            prepareFailure?.let { throw it }
            return preparation
        }
        override fun recordTransportAcknowledged(commandId: String, ackAtMs: Long) { effects += "ack:$commandId" }
        override fun recordSubmitted(commandId: String) { effects += "submitted:$commandId" }
        override fun recordPreEffectRefusal(commandId: String, tmpId: String, googleConversationId: String, membersChanged: Boolean) {
            effects += "refusal:$commandId:$tmpId:$googleConversationId"
            refusalMembersChanged += membersChanged
        }
        val refusalMembersChanged = mutableListOf<Boolean>()
        var groupVerification = RcsNativeGroupVerification.Proven
        var groupObservation = ""
        var groupRouteCurrent = true
        var groupRoute = ""
        override fun verifyGroupRoute(observationJson: String, nowMs: Long): Boolean {
            groupRoute = observationJson
            nowValues += nowMs
            return groupRouteCurrent
        }
        override fun provedGroupMemberRevision(conversationId: String): ULong? = 42uL
        override fun verifyGroupObservation(observationJson: String, nowMs: Long): RcsNativeGroupVerification {
            groupObservation = observationJson
            nowValues += nowMs
            return groupVerification
        }
        override fun recordOutcomeUnknown(commandId: String, tmpId: String, googleConversationId: String) { effects += "unknown:$commandId:$tmpId:$googleConversationId" }
    }

    private class FakePreparation(
        private val facts: String = "facts",
        private val factsFailure: Throwable? = null,
        private val beginFailure: Throwable? = null,
        private val committed: FakeCommitted = FakeCommitted(),
    ) : NativeRcsPreparationPort {
        var beginCalls = 0
        var closeCalls = 0
        override fun factsJson(): String = factsFailure?.let { throw it } ?: facts
        override fun begin(observationJson: String, nowMs: Long): NativeRcsCommittedPort {
            beginCalls++
            beginFailure?.let { throw it }
            return committed
        }
        override fun close() { closeCalls++ }
    }

    private class FakeCommitted(
        private val commandId: String = "command",
        private val commitJson: String = "commit",
        private val commitFailure: Throwable? = null,
        private val closeFailure: Throwable? = null,
    ) : NativeRcsCommittedPort {
        var closeCalls = 0
        override fun commandId() = commandId
        override fun commitJson(): String = commitFailure?.let { throw it } ?: commitJson
        override fun tmpId() = "tmp"
        override fun googleConversationId() = "google"
        override fun close() {
            closeCalls++
            closeFailure?.let { throw it }
        }
    }

    private var now = 100L
    private var released = 0
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsNativeCoreAdapterGatewaySmokeTest : GatewayTestBase() {
    @Test fun `factory keeps its captured NativeGateway owner after retirement`() {
        enrollAndUnlock()
        val nativeLease = checkNotNull(NativeGateway.acquireRcsSendLease(context, "ticket-native") {})
        assertEquals(
            1uL,
            gatewayNextRcsMappingRevision(nativeLease.client, "00000000-0000-4000-8000-000000000001"),
        )
        assertEquals(
            1uL,
            gatewayNextRcsContextTuple(nativeLease.client, "native-smoke-runtime", 1u, 1u, "native-smoke-pairing").contextRevision,
        )
        assertTrue(runCatching { gatewayPrepareNativeRcsSend(nativeLease.client, "foreign-command", 1L) }.isFailure)
        assertFalse(gatewayHasPendingRcsMediaCaption(nativeLease.client, "00000000-0000-4000-8000-000000000099"))
        org.junit.Assert.assertThrows(MobileBindingsException.NotFound::class.java) { gatewayPrepareNativeRcsMediaCaptionSend(nativeLease.client, "00000000-0000-4000-8000-000000000099", 1L) }
        org.junit.Assert.assertThrows(MobileBindingsException.InvalidRequest::class.java) { gatewayRecordRcsMediaCaptionCommit(nativeLease.client, "00000000-0000-4000-8000-000000000099") }
        org.junit.Assert.assertThrows(MobileBindingsException.InvalidRequest::class.java) { gatewayRecordRcsMediaCaptionOutcome(nativeLease.client, "00000000-0000-4000-8000-000000000099", "ok", 1L) }
        assertTrue(runCatching { RcsNativeCoreAdapter(context, RcsNativeClock { 1L }, mediaAttachmentIndex = 0u, mediaCaption = true) }.isFailure)
        // Through the real library: no digest for a conversation that is not a Live group, and an
        // unparseable route observation is refused rather than advancing the context.
        assertEquals(null, gatewayProvedGroupMemberDigest(nativeLease.client, "00000000-0000-4000-8000-000000000001"))
        assertTrue(runCatching { gatewayVerifyRcsGroupRoute(nativeLease.client, "not json", 1L) }.isFailure)
        assertTrue(runCatching { gatewayRecordRcsOutcomeUnknown(nativeLease.client, "foreign-command", "foreign-tmp", "foreign-google") }.isFailure)
        val adapter = RcsNativeCoreAdapter(context, RcsNativeClock { 1L })
        var revocations = 0
        val retiredLease = checkNotNull(adapter.acquire("ticket-retired") { revocations++ })
        assertTrue(runCatching { retiredLease.verifyGroupCarrierRoute("00000000-0000-4000-8000-000000000001", "not json") }.isFailure)
        assertEquals(
            RcsNativeContextTuple(1u, 1u, 1u),
            retiredLease.nextContextTuple("runtime-a", 3u, 5u, "pairing-a"),
        )

        NativeGateway.closeForTest()
        assertEquals(1, revocations)
        checkNotNull(NativeGateway.open(context))

        assertTrue(runCatching {
            retiredLease.nextContextTuple("runtime-stale", 7u, 11u, "pairing-stale")
        }.isFailure)
        assertTrue(runCatching {
            gatewayNextRcsMappingRevision(nativeLease.client, "00000000-0000-4000-8000-000000000002")
        }.isFailure)

        val currentLease = checkNotNull(adapter.acquire("ticket-current") {})
        assertEquals(
            RcsNativeContextTuple(1u, 1u, 1u),
            currentLease.nextContextTuple("runtime-b", 13u, 17u, "pairing-b"),
        )
        retiredLease.close()
        currentLease.close()
        nativeLease.close()
    }
}
