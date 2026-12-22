package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.SyncDiagnostics
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

@org.junit.runner.RunWith(org.robolectric.RobolectricTestRunner::class)
@org.robolectric.annotation.Config(sdk = [35])
class RcsNativeSendCoordinatorTest {
    @Test fun `mapping reopens only a newly active receive lane even if later facts fail`() {
        for ((before, after) in listOf(false to true, true to true, false to false)) {
            val states = ArrayDeque(listOf(before, after))
            val reopened = mutableListOf<String>()
            val harness = Harness(bindFacts = false, hasActiveReceiveLane = { states.removeFirst() }, onReceiveLaneReopened = { reopened.add(it) })
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
            assertEquals(if (!before && after) listOf("google") else emptyList<String>(), reopened)
        }
    }

    @Test fun `refused mapping and callback failures do not change send outcome`() {
        var reopened = 0
        val refused = Harness(targetVerification = RcsNativeMappingVerification.Refused, hasActiveReceiveLane = { false }, onReceiveLaneReopened = { reopened++ })
        assertEquals(RcsNativeSendOutcome.REFUSED, refused.execute())
        assertEquals(0, reopened)
        val baseline = Harness().execute()
        assertEquals(baseline, Harness(hasActiveReceiveLane = { error("lane") }).execute())
        var calls = 0
        assertEquals(baseline, Harness(hasActiveReceiveLane = { calls++ > 0 }, onReceiveLaneReopened = { error("callback") }).execute())
        calls = 0
        assertEquals(baseline, Harness(hasActiveReceiveLane = { if (calls++ == 0) false else error("lane") }).execute())
    }

    @Test fun `lane reopen callback runs after lease closes even on later failures`() {
        val expected = mapOf(
            "prepare" to listOf("route_unregister", "revoke", "lease_close", "reopened"),
            "facts" to listOf("route_unregister", "revoke", "preparation_close", "lease_close", "reopened"),
            "begin" to listOf("route_unregister", "revoke", "preparation_close", "lease_close", "reopened"),
            "commit" to listOf("route_unregister", "revoke", "committed_close", "preparation_close", "lease_close", "reopened"),
            "none" to listOf("route_unregister", "revoke", "committed_close", "preparation_close", "lease_close", "reopened"),
        )
        for ((failure, sequence) in expected) {
            var calls = 0
            val events = mutableListOf<String>()
            Harness(
                prepareFailure = failure == "prepare",
                bindFacts = failure != "facts",
                beginFailure = failure == "begin",
                commitFailure = failure == "commit",
                hasActiveReceiveLane = { calls++ > 0 },
                routeChanges = RcsNativeRouteChangeRevoker { _, _ -> AutoCloseable { events += "route_unregister" } },
                onReceiveLaneReopened = { events += "reopened" },
                events = events,
            ).execute()
            assertEquals(failure, sequence, events)
        }
    }

    @Test fun `retired mapping refusal schedules status without admission`() {
        var uploads = 0
        val harness = Harness(targetVerification = RcsNativeMappingVerification.RetiredRefused, onRefusalRecorded = { uploads++ })
        val records = mutableListOf<String>()
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        }
        assertTrue(records.any { it.endsWith("29=93") })
        assertEquals(1, uploads)
        assertEquals(0, harness.lease.prepareCalls)
        assertEquals(0, harness.lease.beginCalls)
        assertEquals("", harness.go.boundFacts)
        assertEquals(0, harness.go.commitCalls)
    }

    @Test fun `nonretired mapping refusal does not schedule status`() {
        var uploads = 0
        val harness = Harness(targetVerification = RcsNativeMappingVerification.Refused, onRefusalRecorded = { uploads++ })
        val records = mutableListOf<String>()
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        }
        assertTrue(records.any { it.endsWith("29=93") })
        assertEquals(0, uploads)
    }

    @Test fun `retired mapping callback failure remains refused and records diagnostic`() {
        val records = mutableListOf<String>()
        val harness = Harness(targetVerification = RcsNativeMappingVerification.RetiredRefused, onRefusalRecorded = { error("unavailable") })
        dev.peppy.mobile.diagnostics.SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        }
        assertTrue(records.any { it.endsWith("29=41") })
        assertTrue(records.any { it.endsWith("29=93") })
    }
    @Test fun `carrier route probe does not perform a send and records its result`() {
        val records = mutableListOf<String>()
        val harness = Harness()
        harness.lease.carrierRouteCurrent = true
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.CARRIER_ONLY, harness.coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route")))
        }
        assertEquals(listOf("command" to ROUTE_OBSERVATION), harness.lease.carrierRouteVerified)
        assertEquals(0, harness.go.bindTargetCalls)
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(0, harness.go.commitCalls)
        assertEquals(1, harness.go.revokes)
        assertEquals(1, harness.lease.closes)
        assertEquals(listOf(403L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `carrier route probe refuses a mismatched sim before preparing`() {
        val harness = Harness()
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "other")))
        assertEquals(0, harness.go.prepares)
    }

    @Test fun `invalid carrier route preparation revokes its ticket`() {
        val harness = Harness(invalidPrepared = true)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route")))
        assertEquals(1, harness.go.revokes)
        assertEquals(0, harness.lease.closes)
    }

    @Test fun `carrier route verification refusal revokes the ticket without recording an outcome`() {
        val harness = Harness()
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route")))
        }
        assertEquals(1, harness.go.revokes)
        assertEquals(1, harness.lease.closes)
        assertEquals(0, harness.lease.refusalRecords)
        assertEquals(0, harness.lease.outcomeUnknownRecords)
        assertEquals(listOf(72L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `carrier route steps are ordered and failures release acquired resources`() {
        val steps = listOf("route", "owner", "current", "clock", "prepare", "register", "acquire", "tuple", "revision", "bind", "verify")
        (listOf<String?>(null) + steps).forEach { failAt ->
            val calls = mutableListOf<String>()
            fun step(name: String) {
                calls += name
                if (name == failAt) throw IllegalStateException(name)
            }
            val harness = Harness()
            val go = object : RcsNativeGoOperation by harness.go {
                override fun ownerGeneration(): Long { step("owner"); return 1 }
                override fun isCurrent(): Boolean { step("current"); return true }
                override fun prepare(command: RcsNativeCommand, canonicalizerRevision: Int, route: RcsNativeRouteEvidence, expectedMemberDigest: String?): RcsNativePrepared {
                    step("prepare")
                    assertEquals(null, expectedMemberDigest)
                    return harness.go.prepare(command, canonicalizerRevision, route, expectedMemberDigest)
                }
                override fun bindRoute(ticketId: String, tuple: RcsNativeContextTuple, mappingRevision: ULong, observedAtMs: Long): String {
                    step("bind")
                    return harness.go.bindRoute(ticketId, tuple, mappingRevision, observedAtMs)
                }
                override fun classifyTarget(ticketId: String, classify: (String) -> RcsNativeTarget): RcsNativeTarget? = throw AssertionError("classification forbidden")
                override fun bindTarget(ticketId: String, googleConversationId: String, snapshotToken: String): String = throw AssertionError("target binding forbidden")
                override fun bindFacts(ticketId: String, factsJson: String): Boolean = throw AssertionError("facts forbidden")
                override fun commit(ticketId: String, exactCommitJson: String): RcsNativeCommitResult = throw AssertionError("commit forbidden")
            }
            val lease = object : RcsNativeCoreLease by harness.lease {
                override fun nextContextTuple(runIncarnation: String, runGeneration: ULong, streamEpoch: ULong, pairingEvidenceId: String): RcsNativeContextTuple {
                    step("tuple")
                    return harness.lease.nextContextTuple(runIncarnation, runGeneration, streamEpoch, pairingEvidenceId)
                }
                override fun nextMappingRevision(conversationId: String): ULong { step("revision"); return 1uL }
                override fun verifyGroupCarrierRoute(commandId: String, exactObservationJson: String): Boolean { step("verify"); return true }
                override fun verifyMapping(exactObservationJson: String): RcsNativeMappingVerification = throw AssertionError("mapping forbidden")
                override fun verifySendMapping(commandId: String, exactObservationJson: String): RcsNativeMappingVerification = throw AssertionError("send mapping forbidden")
                override fun verifyGroupRoute(exactObservationJson: String): Boolean = throw AssertionError("group route forbidden")
                override fun provedGroupMemberRevision(conversationId: String): ULong? = throw AssertionError("group revision forbidden")
                override fun classifyTarget(conversationId: String, recipient: String, exactSnapshotJson: String): RcsNativeTarget = throw AssertionError("classification forbidden")
                override fun classifyGroupTarget(conversationId: String, exactSnapshotJson: String): RcsNativeTarget = throw AssertionError("group classification forbidden")
                override fun verifyGroupObservation(exactObservationJson: String): RcsNativeGroupVerification = throw AssertionError("group observation forbidden")
                override fun prepare(commandId: String, nowMs: Long): RcsNativePreparation = throw AssertionError("core preparation forbidden")
                override fun beforeEffect(): Boolean = throw AssertionError("effect forbidden")
                override fun recordPreEffectRefusal(membersChanged: Boolean): Boolean = throw AssertionError("refusal forbidden")
                override fun recordOutcomeUnknown(): Boolean = throw AssertionError("unknown outcome forbidden")
                override fun recordTransportAcknowledged(tmpId: String, googleConversationId: String): Boolean = throw AssertionError("ack forbidden")
                override fun recordSubmitted(tmpId: String, googleConversationId: String): Boolean = throw AssertionError("submission forbidden")
            }
            val factory = object : RcsNativeCoreLeaseFactory {
                override fun acquire(ticketId: String, revoker: () -> Unit): RcsNativeCoreLease { step("acquire"); return lease }
                override fun groupMemberDigest(conversationId: String): String? = error("digest must not be read")
            }
            var registrationClosed = 0
            val coordinator = RcsNativeSendCoordinator(
                go, factory, RcsNativeRouteReader { step("route"); ROUTE },
                RcsNativeClock { step("clock"); 100L }, 1,
                RcsNativeRouteChangeRevoker { _, _ -> step("register"); AutoCloseable { registrationClosed++ } },
            )
            val outcome = coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route"))
            assertEquals(if (failAt == null) RcsNativeSendOutcome.CARRIER_ONLY else RcsNativeSendOutcome.REFUSED, outcome)
            assertEquals(if (failAt == null) steps else steps.take(steps.indexOf(failAt) + 1), calls)
            val failedAt = if (failAt == null) steps.size else steps.indexOf(failAt)
            assertEquals(if (failedAt > steps.indexOf("prepare")) 1 else 0, harness.go.revokes)
            assertEquals(if (failedAt > steps.indexOf("register")) 1 else 0, registrationClosed)
            assertEquals(if (failedAt > steps.indexOf("acquire")) 1 else 0, harness.lease.closes)
            assertEquals(0, harness.go.bindTargetCalls)
            assertEquals(0, harness.lease.beginCalls)
            assertEquals(0, harness.go.commitCalls)
        }
    }

    @Test fun `interrupted carrier route probe restores interruption and releases resources`() {
        val harness = Harness()
        var registrationCloses = 0
        val lease = object : RcsNativeCoreLease by harness.lease {
            override fun nextContextTuple(runIncarnation: String, runGeneration: ULong, streamEpoch: ULong, pairingEvidenceId: String): RcsNativeContextTuple =
                throw InterruptedException()
        }
        val coordinator = RcsNativeSendCoordinator(
            harness.go, RcsNativeCoreLeaseFactory { _, _ -> lease }, RcsNativeRouteReader { ROUTE },
            RcsNativeClock { 100L }, 1,
            RcsNativeRouteChangeRevoker { _, _ -> AutoCloseable { registrationCloses++ } },
        )
        try {
            assertEquals(RcsNativeSendOutcome.REFUSED, coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route")))
            assertTrue(Thread.currentThread().isInterrupted)
            assertEquals(1, harness.go.revokes)
            assertEquals(1, registrationCloses)
            assertEquals(1, harness.lease.closes)
            assertEquals(0, harness.lease.refusalRecords)
            assertEquals(0, harness.lease.outcomeUnknownRecords)
        } finally {
            Thread.interrupted()
        }
    }

    @Test fun `durable refusal schedules its status once while early refusals remain quiet`() {
        var uploads = 0
        val rejected = Harness(commitResult = RcsNativeCommitResult.Rejected, onRefusalRecorded = { uploads++ })
        assertEquals(RcsNativeSendOutcome.REFUSED, rejected.execute())
        assertEquals(1, rejected.lease.refusalRecords)
        assertEquals(1, uploads)

        val early = Harness(target = RcsNativeTarget.Unknown, onRefusalRecorded = { uploads++ })
        assertEquals(RcsNativeSendOutcome.REFUSED, early.execute())
        assertEquals(0, early.lease.refusalRecords)
        assertEquals(1, uploads)

        val failedWrite = Harness(commitResult = RcsNativeCommitResult.Rejected, refusalRecorded = false, onRefusalRecorded = { uploads++ })
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, failedWrite.execute())
        assertEquals(1, uploads)
    }

    @Test fun `group commit refusal schedules status and scheduling failure cannot change recorded outcome`() {
        var uploads = 0
        val changed = Harness(groupDigest = "digest", commitResult = RcsNativeCommitResult.MembersChanged, onRefusalRecorded = { uploads++ })
        assertEquals(RcsNativeSendOutcome.MEMBERS_CHANGED, changed.execute())
        assertEquals(1, uploads)

        val failedWake = Harness(commitResult = RcsNativeCommitResult.Rejected, onRefusalRecorded = { error("scheduler unavailable") })
        assertEquals(RcsNativeSendOutcome.REFUSED, failedWake.execute())
        assertEquals(0, failedWake.lease.outcomeUnknownRecords)
    }

    @Test fun `forwards opaque bytes in the required order before a single commit`() {
        val harness = Harness()
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
        assertEquals(CANDIDATE, harness.lease.classifiedSnapshot)
        assertEquals(listOf(ROUTE_OBSERVATION, FULL_OBSERVATION), harness.lease.verified)
        assertEquals(FULL_OBSERVATION, harness.lease.begun)
        assertEquals(FACTS, harness.go.boundFacts)
        assertEquals(COMMIT, harness.go.committedJson)
        assertEquals(1, harness.go.commitCalls)
    }

    @Test fun `the target observation is verified against the command being sent`() {
        val harness = Harness()

        harness.execute()

        assertEquals(listOf(ROUTE_OBSERVATION), harness.lease.routeVerified)
        assertEquals(listOf(COMMAND.commandId to FULL_OBSERVATION), harness.lease.sendVerified)
    }

    @Test fun `ticket before lease refusal and held retirement revoke only its ticket`() {
        val held = Harness(factoryReturnsNull = true)
        assertEquals(RcsNativeSendOutcome.REFUSED, held.execute())
        assertEquals(1, held.go.revokes)
        assertEquals(0, held.lease.coreCalls)

        var revoker: (() -> Unit)? = null
        val retired = Harness(acquire = { _, revoke -> revoker = revoke; retiredLease() })
        revoker = null
        assertEquals(RcsNativeSendOutcome.SUBMITTED, retired.execute())
        revoker?.invoke()
        assertEquals(1, retired.go.commitCalls)
        assertEquals(RcsNativeRevokeResult.Late, retired.go.lastRevoke)

        val fresh = Harness()
        assertEquals(RcsNativeSendOutcome.SUBMITTED, fresh.execute())
        assertEquals(1, fresh.go.commitCalls)
    }

    @Test fun `refusal branches never commit`() {
        val cases = listOf(
            Harness(routeVerification = RcsNativeMappingVerification.Refused),
            Harness(target = RcsNativeTarget.Unknown),
            Harness(target = RcsNativeTarget.Ambiguous),
            Harness(bindFacts = false),
            Harness(bindTargetFailure = true),
        )
        cases.forEach { harness ->
            assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
            assertEquals(0, harness.go.commitCalls)
            assertEquals(1, harness.lease.closes)
        }
    }

    @Test fun `carrier only target revokes the ticket without binding or beginning`() {
        val harness = Harness(target = RcsNativeTarget.CarrierOnly)

        assertEquals(RcsNativeSendOutcome.CARRIER_ONLY, harness.execute())
        assertEquals(0, harness.go.bindTargetCalls)
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(0, harness.go.commitCalls)
        assertEquals(1, harness.go.revokes)
    }

    @Test fun `guard rejection does not classify core facts begin or commit`() {
        val harness = Harness(guardTarget = null)

        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals("", harness.lease.classifiedSnapshot)
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(0, harness.go.commitCalls)
    }

    @Test fun `prebegin failure refuses but begin failure is durability unknown`() {
        val prebegin = Harness(prepareFailure = true)
        assertEquals(RcsNativeSendOutcome.REFUSED, prebegin.execute())
        assertEquals(1, prebegin.go.revokes)
        val begin = Harness(beginFailure = true)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, begin.execute())
        assertEquals(1, begin.go.revokes)
        assertEquals(0, begin.go.commitCalls)
        assertEquals(1, begin.lease.outcomeUnknownRecords)
    }

    @Test fun `a phone rule hold at the carrier route probe is held, revokes its ticket and records only the rule_held code`() {
        val records = mutableListOf<String>()
        var refusals = 0
        val harness = Harness(carrierRouteRuleHeld = true, onRefusalRecorded = { refusals++ })
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsNativeSendOutcome.HELD, harness.executeCarrierRoute())
        }

        assertEquals(1, harness.go.revokes)
        assertEquals(0, harness.lease.refusalRecords)
        assertEquals(0, harness.lease.outcomeUnknownRecords)
        assertEquals(0, refusals)
        // Only the group rule_held code: no route_not_current record for a hold.
        assertEquals(listOf(464L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `a phone rule hold at prepare is held, revokes its ticket and records nothing`() {
        var refusals = 0
        val harness = Harness(prepareRuleHeld = true, onRefusalRecorded = { refusals++ })
        assertEquals(RcsNativeSendOutcome.HELD, harness.execute())
        assertEquals(1, harness.go.revokes)
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(0, harness.lease.refusalRecords)
        assertEquals(0, harness.lease.outcomeUnknownRecords)
        assertEquals(0, refusals)
    }

    @Test fun `a phone rule hold at begin is held and never commits, acknowledges or records an outcome`() {
        var refusals = 0
        val harness = Harness(beginRuleHeld = true, onRefusalRecorded = { refusals++ })
        assertEquals(RcsNativeSendOutcome.HELD, harness.execute())
        assertEquals(0, harness.go.commitCalls)
        assertEquals(0, harness.lease.acknowledgements)
        assertEquals(0, harness.lease.refusalRecords)
        assertEquals(0, harness.lease.outcomeUnknownRecords)
        assertEquals(0, refusals)
        assertEquals(1, harness.go.revokes)
    }

    @Test fun `held sends record their own fixed codes and no refusal or unknown code`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            Harness(prepareRuleHeld = true).execute()
            Harness(groupDigest = "digest", beginRuleHeld = true).execute()
        }
        assertEquals(listOf(465L, 464L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `post admission uncertainty records the exact attempt once without rewriting accepted`() {
        listOf(
            Harness(commitResult = RcsNativeCommitResult.OutcomeUnknown),
            Harness(commitFailure = true),
            Harness(beginFailure = true),
        ).forEach { harness ->
            assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, harness.execute())
            assertEquals(1, harness.lease.outcomeUnknownRecords)
        }

        val refused = Harness(routeVerification = RcsNativeMappingVerification.Refused)
        assertEquals(RcsNativeSendOutcome.REFUSED, refused.execute())
        assertEquals(0, refused.lease.outcomeUnknownRecords)

        val accepted = Harness()
        assertEquals(RcsNativeSendOutcome.SUBMITTED, accepted.execute())
        assertEquals(0, accepted.lease.outcomeUnknownRecords)
    }

    @Test fun `route change after final reread revokes before commit and unregisters`() {
        val routeChanges = FakeRouteChangeRevoker()
        val harness = Harness(routeChanges = routeChanges, fireRouteChangeAfterFinalRead = true)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals(2, harness.go.revokes)
        assertEquals(1, harness.go.commitCalls)
        assertEquals(0, harness.go.dispatches)
        assertEquals(1, harness.lease.refusalRecords)
        assertEquals(1, routeChanges.closes)
    }

    @Test fun `post begin drift records preeffect refusal and recorder failure is unknown`() {
        val drift = Harness(refreshedRoute = ROUTE.copy(ownNumberRaw = "+15559999"))
        assertEquals(RcsNativeSendOutcome.REFUSED, drift.execute())
        assertEquals(1, drift.lease.refusalRecords)
        assertEquals(0, drift.go.commitCalls)
        val persistenceFailure = Harness(currentAfterBegin = false, refusalRecorded = false)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, persistenceFailure.execute())
        assertEquals(1, persistenceFailure.lease.refusalRecords)
    }

    @Test fun `accepted persistence failures and go commit exception are unknown without retry`() {
        val ackFailure = Harness(acknowledged = false)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, ackFailure.execute())
        assertEquals(1, ackFailure.go.commitCalls)
        val commitFailure = Harness(commitFailure = true)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, commitFailure.execute())
        assertEquals(1, commitFailure.go.commitCalls)
        assertEquals(1, commitFailure.go.revokes)
    }

    @Test fun `before effect persistence failure is unknown without a go effect`() {
        val harness = Harness(beforeEffectRecorded = false)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, harness.execute())
        assertEquals(1, harness.lease.beforeEffectCalls)
        assertEquals(0, harness.go.commitCalls)
        assertEquals(1, harness.lease.outcomeUnknownRecords)
    }

    @Test fun `owned invalid prepared ticket is revoked even when its metadata is refused`() {
        val harness = Harness(invalidPrepared = true)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals(1, harness.go.revokes)
        assertEquals(0, harness.lease.coreCalls)
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
    }

    @Test fun `rejected unconsumed ticket is recorded then revoked and accepted late revoke preserves submission`() {
        val rejected = Harness(commitResult = RcsNativeCommitResult.Rejected)
        assertEquals(RcsNativeSendOutcome.REFUSED, rejected.execute())
        assertEquals(1, rejected.lease.refusalRecords)
        assertEquals(1, rejected.go.revokes)
        assertEquals(RcsNativeSendOutcome.SUBMITTED, Harness().execute())
        val accepted = Harness()
        assertEquals(RcsNativeSendOutcome.SUBMITTED, accepted.execute())
        assertEquals(1, accepted.go.revokes)
        assertEquals(1, accepted.lease.acknowledgements)
    }

    @Test fun `route freshness is inclusive through thirty seconds and rejects future overflow`() {
        listOf(29_999L to RcsNativeSendOutcome.SUBMITTED, 30_000L to RcsNativeSendOutcome.SUBMITTED, 30_001L to RcsNativeSendOutcome.REFUSED).forEach { (age, expected) ->
            val now = 100_000L
            val harness = Harness(nowMs = now, refreshedRoute = ROUTE.copy(observedAtMs = now - age))
            assertEquals(expected, harness.execute())
        }
        assertEquals(RcsNativeSendOutcome.REFUSED, Harness(nowMs = 100_000, refreshedRoute = ROUTE.copy(observedAtMs = 100_001)).execute())
        assertEquals(RcsNativeSendOutcome.REFUSED, Harness(nowMs = Long.MAX_VALUE, refreshedRoute = ROUTE.copy(observedAtMs = Long.MAX_VALUE)).execute())
    }

    @Test fun `reentrant execution is refused without another prepare and resources close once`() {
        lateinit var coordinator: RcsNativeSendCoordinator
        val harness = Harness(onPrepare = { assertEquals(RcsNativeSendOutcome.REFUSED, coordinator.execute(COMMAND)) })
        coordinator = harness.coordinator
        assertEquals(RcsNativeSendOutcome.SUBMITTED, coordinator.execute(COMMAND))
        assertEquals(1, harness.go.prepares)
        assertEquals(1, harness.lease.closes)
        assertEquals(1, harness.lease.preparationCloses)
        assertEquals(1, harness.lease.committedCloses)
    }

    @Test fun `clock failure before begin refuses without starting core admission`() {
        val harness = Harness(clockThrowsAt = 3)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(1, harness.go.revokes)
        assertEquals(1, harness.lease.closes)
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
    }

    @Test fun `post begin clock failure revokes the outstanding ticket once and releases the gate`() {
        val harness = Harness(clockThrowsAt = 4)
        assertEquals(RcsNativeSendOutcome.OUTCOME_UNKNOWN, harness.execute())
        assertEquals(1, harness.lease.beginCalls)
        assertEquals(0, harness.go.commitCalls)
        assertEquals(1, harness.go.revokes)
        assertEquals(1, harness.lease.closes)
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
    }

    @Test fun `a one to one target sends no digest and verifies through the mapping path only`() {
        val harness = Harness()
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
        assertNull(harness.go.lastDigest)
        assertEquals(listOf(ROUTE_OBSERVATION, FULL_OBSERVATION), harness.lease.verified)
        assertTrue(harness.lease.groupVerified.isEmpty())
    }

    @Test fun `a live group binds the proved revision, sends the digest, and re-proves instead of mapping`() {
        val harness = Harness(groupDigest = "digest")
        assertEquals(RcsNativeSendOutcome.SUBMITTED, harness.execute())
        assertEquals("digest", harness.go.lastDigest)
        assertEquals(PROVED_REVISION, harness.go.routeRevision)
        assertEquals(listOf(ROUTE_OBSERVATION), harness.lease.groupRouteVerified)
        assertEquals(listOf(FULL_OBSERVATION), harness.lease.groupVerified)
        assertTrue(harness.lease.verified.isEmpty())
        assertEquals(FULL_OBSERVATION, harness.lease.begun)
        assertEquals(1, harness.go.commitCalls)
    }

    @Test fun `a group whose route context is not current refuses before classification or any admission`() {
        val harness = Harness(groupDigest = "digest", groupRouteCurrent = false)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals("", harness.lease.classifiedSnapshot)
        assertTrue(harness.lease.groupVerified.isEmpty())
        assertEquals(0, harness.lease.beginCalls)
        assertEquals(0, harness.go.commitCalls)
    }

    @Test fun `group diagnostics record one fixed reason per send and nothing for one to one`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            Harness(groupDigest = "digest").execute()
            Harness(groupDigest = "digest", groupRouteCurrent = false).execute()
            Harness(groupDigest = "digest", groupVerification = RcsNativeGroupVerification.MembersChanged).execute()
            Harness(groupDigest = "digest", beginFailure = true).execute()
            Harness(groupDigest = "digest", target = RcsNativeTarget.Unknown).execute()
            Harness(groupDigest = "digest", groupVerification = RcsNativeGroupVerification.Refused).execute()
            Harness(groupDigest = "digest", commitResult = RcsNativeCommitResult.Rejected).execute()
            Harness().execute()
        }
        // submitted, route_not_current, members_changed, outcome_unknown, target_refused, proof_refused, commit_rejected, direct submitted
        assertEquals(listOf(68L, 72L, 69L, 70L, 73L, 74L, 76L, 79L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `one to one diagnostics use only fixed direct send codes`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            Harness().execute()
            Harness(target = RcsNativeTarget.CarrierOnly).execute()
            Harness(routeVerification = RcsNativeMappingVerification.Refused).execute()
            Harness(target = RcsNativeTarget.Unknown).execute()
            Harness(beginFailure = true).execute()
        }

        assertEquals(listOf(79L, 80L, 81L, 82L, 86L), records.map { it.substringAfterLast("29=").toLong() })
    }

    @Test fun `previously generic refusals identify the failed gate without recording inputs`() {
        val cases = listOf(
            Harness(initialRoute = null) to 89L,
            Harness(ownerGeneration = 0L) to 90L,
            Harness(currentAtStart = false) to 90L,
            Harness(invalidPrepared = true) to 91L,
            Harness(factoryReturnsNull = true) to 92L,
            Harness(targetVerification = RcsNativeMappingVerification.Refused) to 93L,
            Harness(bindFacts = false) to 94L,
            Harness(refreshedRoute = ROUTE.copy(ownNumberRaw = "private-own-number")) to 95L,
            Harness(onPrepare = { throw IllegalStateException("private-google-response") }) to 96L,
            Harness(bindTargetFailure = true) to 97L,
            Harness(prepareFailure = true) to 98L,
        )
        cases.forEach { (harness, reason) ->
            val records = mutableListOf<String>()
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
                assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
            }
            assertEquals(listOf("event=27 session=1 timestamp_ms=10 trace=0 29=$reason"), records)
            assertEquals(0, harness.go.commitCalls)
        }
    }

    @Test fun `group members changed before any admission refuses with no commit and no ledger row`() {
        listOf(
            Harness(groupDigest = "digest", groupVerification = RcsNativeGroupVerification.MembersChanged),
            Harness(groupDigest = "digest", beginMembersChanged = true),
            Harness(groupDigest = "digest", prepareMembersChanged = true),
        ).forEach { harness ->
            assertEquals(RcsNativeSendOutcome.MEMBERS_CHANGED, harness.execute())
            assertEquals(0, harness.go.commitCalls)
            assertEquals(0, harness.lease.refusalRecords)
        }
    }

    @Test fun `media wrapper settles group changes detected during prepare or verification`() {
        listOf(
            Harness(groupDigest = "digest", prepareMembersChanged = true),
            Harness(groupDigest = "digest", groupVerification = RcsNativeGroupVerification.MembersChanged),
        ).forEach { harness ->
            val outcomes = mutableListOf<String>()
            val core = object : RcsMediaSendCore {
                override fun decrypt(attachmentId: String, destinationDir: String): String = error("reference already uploaded")
                override fun markUploading(attachment: RcsMediaAttachment) = error("reference already uploaded")
                override fun markReferenceReady(attachment: RcsMediaAttachment, mediaRef: String, uploadedAtMs: Long) = error("reference already uploaded")
                override fun recordOutcome(attachment: RcsMediaAttachment, outcome: String, atMs: Long) { outcomes += outcome }
                override fun recordCaptionOutcome(commandId: String, outcome: String, atMs: Long) = error("unused")
            }
            val media = RcsMediaSendCoordinator(
                RcsMediaPrivateFiles(androidx.test.core.app.ApplicationProvider.getApplicationContext()),
                RcsMediaTransferQueue(java.util.concurrent.Executor(Runnable::run)), core,
                object : RcsMediaSendGo { override fun upload(path: java.io.File, attachment: RcsMediaAttachment): RcsMediaUploadResult = error("reference already uploaded") },
                { command, _, _ -> harness.coordinator.execute(command) }, { 100L },
                sendCaption = { _, _ -> error("unused") },
            )
            media.submit(RcsMediaAttachment(COMMAND.commandId, COMMAND.conversationId, COMMAND.recipient, 0u, "attachment", "image/jpeg", "photo.jpg", 1u, uploadRequired = false))
            assertEquals(listOf("members_changed"), outcomes)
            assertEquals(0, harness.go.commitCalls)
        }
    }

    @Test fun `go members changed at commit is a definite refusal that records the membership flag`() {
        val harness = Harness(groupDigest = "digest", commitResult = RcsNativeCommitResult.MembersChanged)
        assertEquals(RcsNativeSendOutcome.MEMBERS_CHANGED, harness.execute())
        assertEquals(1, harness.lease.refusalRecords)
        assertEquals(listOf(true), harness.lease.refusalMembersChangedLog)
        assertEquals(0, harness.lease.outcomeUnknownRecords)
    }

    @Test fun `a group that is not live refuses before any ticket is bound to a route`() {
        val harness = Harness(groupDigest = "digest", proved = false)
        assertEquals(RcsNativeSendOutcome.REFUSED, harness.execute())
        assertEquals(0, harness.go.bound)
        assertEquals(0, harness.go.commitCalls)
    }

    @Test fun `group prepare-time members changed and lease refusals record their group codes, one to one records direct-send refusal`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            Harness(groupDigest = "digest", prepareMembersChanged = true).execute()
            Harness(groupDigest = "digest", factoryReturnsNull = true).execute()
            Harness(factoryReturnsNull = true).execute()
        }
        // members_changed (group, prepare), lease_refused (group), direct_send_refused (1:1 lease refusal).
        assertEquals(listOf(69L, 77L, 92L), records.map { it.substringAfterLast("29=").toLong() })
    }

    private fun retiredLease() = FakeLease()

    private class Harness(
        private val routeVerification: RcsNativeMappingVerification = RcsNativeMappingVerification.GoogleConversationAmbiguous,
        private val target: RcsNativeTarget = RcsNativeTarget.Found("google", "token"),
        private val bindFacts: Boolean = true,
        private val bindTargetFailure: Boolean = false,
        private val prepareFailure: Boolean = false,
        private val beginFailure: Boolean = false,
        private val refreshedRoute: RcsNativeRouteEvidence = ROUTE,
        private val currentAfterBegin: Boolean = true,
        private val refusalRecorded: Boolean = true,
        private val acknowledged: Boolean = true,
        private val commitFailure: Boolean = false,
        private val commitResult: RcsNativeCommitResult = RcsNativeCommitResult.Accepted,
        private val invalidPrepared: Boolean = false,
        private val nowMs: Long = 100L,
        private val clockThrowsAt: Int = 0,
        private val factoryReturnsNull: Boolean = false,
        private val routeChanges: RcsNativeRouteChangeRevoker = FakeRouteChangeRevoker(),
        private val fireRouteChangeAfterFinalRead: Boolean = false,
        private val groupDigest: String? = null,
        private val groupVerification: RcsNativeGroupVerification = RcsNativeGroupVerification.Proven,
        private val beginMembersChanged: Boolean = false,
        private val prepareMembersChanged: Boolean = false,
        private val proved: Boolean = true,
        private val groupRouteCurrent: Boolean = true,
        private val guardTarget: RcsNativeTarget? = target,
        private val beforeEffectRecorded: Boolean = true,
        private val initialRoute: RcsNativeRouteEvidence? = ROUTE,
        private val ownerGeneration: Long = 1L,
        private val currentAtStart: Boolean = true,
        private val targetVerification: RcsNativeMappingVerification = RcsNativeMappingVerification.Mapped,
        private val prepareRuleHeld: Boolean = false,
        private val beginRuleHeld: Boolean = false,
        private val carrierRouteRuleHeld: Boolean = false,
        onRefusalRecorded: () -> Unit = {},
        hasActiveReceiveLane: (String) -> Boolean = { true },
        onReceiveLaneReopened: (String) -> Unit = {},
        acquire: ((String, () -> Unit) -> RcsNativeCoreLease?)? = null,
        onPrepare: (() -> Unit)? = null,
        events: MutableList<String> = mutableListOf(),
    ) {
        val go = FakeGo(bindTargetFailure, bindFacts, commitFailure, commitResult, invalidPrepared, currentAfterBegin, onPrepare, prepareMembersChanged, events) { guardTarget }
            .also { it.initialOwnerGeneration = ownerGeneration; it.currentAtStart = currentAtStart }
        val lease = FakeLease(routeVerification, target, bindFacts, prepareFailure, beginFailure, refusalRecorded, acknowledged, groupVerification, beginMembersChanged, proved, groupRouteCurrent, beforeEffectRecorded, targetVerification, prepareRuleHeld, beginRuleHeld, carrierRouteRuleHeld, events)
        private var reads = 0
        private var clockCalls = 0
        val coordinator = RcsNativeSendCoordinator(
            go,
            object : RcsNativeCoreLeaseFactory {
                override fun acquire(ticketId: String, revoker: () -> Unit): RcsNativeCoreLease? =
                    if (factoryReturnsNull) null else acquire?.invoke(ticketId, revoker) ?: lease
                override fun groupMemberDigest(conversationId: String): String? = groupDigest
            },
            RcsNativeRouteReader {
                if (reads++ == 0) initialRoute else refreshedRoute.also {
                    if (fireRouteChangeAfterFinalRead) (routeChanges as FakeRouteChangeRevoker).fire()
                }
            },
            RcsNativeClock { if (++clockCalls == clockThrowsAt) throw IllegalStateException("clock") else nowMs },
            1,
            routeChanges,
            onRefusalRecorded,
            hasActiveReceiveLane,
            onReceiveLaneReopened,
        )
        fun execute() = coordinator.execute(COMMAND)
        fun executeCarrierRoute() = coordinator.execute(COMMAND.copy(carrierRouteSubscriptionId = "route"))
    }

    private class FakeGo(
        private val bindTargetFailure: Boolean,
        private val bindFactsResult: Boolean,
        private val commitFailure: Boolean,
        private val commitResult: RcsNativeCommitResult,
        private val invalidPrepared: Boolean,
        private val currentAfterBegin: Boolean,
        private val onPrepare: (() -> Unit)?,
        private val prepareMembersChanged: Boolean,
        private val events: MutableList<String>,
        private val classification: () -> RcsNativeTarget?,
    ) : RcsNativeGoOperation {
        var prepares = 0; var revokes = 0; var commitCalls = 0; var dispatches = 0; var bindTargetCalls = 0; var boundFacts = ""; var committedJson = ""
        var lastRevoke: RcsNativeRevokeResult = RcsNativeRevokeResult.None
        var lastDigest: String? = null; var routeRevision: ULong? = null; var bound = 0
        private var currentCalls = 0
        private var ticketRevoked = false
        var initialOwnerGeneration = 1L
        var currentAtStart = true
        override fun ownerGeneration() = initialOwnerGeneration
        override fun isCurrent() = if (++currentCalls == 1) currentAtStart else currentAfterBegin
        override fun prepare(command: RcsNativeCommand, canonicalizerRevision: Int, route: RcsNativeRouteEvidence, expectedMemberDigest: String?): RcsNativePrepared {
            prepares++; lastDigest = expectedMemberDigest; ticketRevoked = false; onPrepare?.invoke()
            if (prepareMembersChanged) throw RcsNativeMembersChanged()
            return RcsNativePrepared("ticket", if (invalidPrepared && prepares == 1) "" else CANDIDATE, "run", 1u, 1u, "pair")
        }
        override fun bindRoute(ticketId: String, tuple: RcsNativeContextTuple, mappingRevision: ULong, observedAtMs: Long): String {
            bound++
            routeRevision = mappingRevision
            return ROUTE_OBSERVATION
        }
        override fun classifyTarget(ticketId: String, classify: (String) -> RcsNativeTarget): RcsNativeTarget? =
            classification()?.let { expected -> classify(CANDIDATE).takeIf { expected == it } }
        override fun bindTarget(ticketId: String, googleConversationId: String, snapshotToken: String): String {
            bindTargetCalls++
            if (bindTargetFailure) throw IllegalStateException("bind")
            return FULL_OBSERVATION
        }
        override fun bindFacts(ticketId: String, factsJson: String) = bindFactsResult.also { boundFacts = factsJson }
        override fun commit(ticketId: String, exactCommitJson: String): RcsNativeCommitResult {
            commitCalls++; if (commitFailure) throw IllegalStateException("commit"); committedJson = exactCommitJson; if (!ticketRevoked) dispatches++; return if (ticketRevoked) RcsNativeCommitResult.Rejected else commitResult
        }
        override fun revoke(ticketId: String): RcsNativeRevokeResult { revokes++; events += "revoke"; ticketRevoked = true; return RcsNativeRevokeResult.Late.also { lastRevoke = it } }
    }

    private class FakeLease(
        private val routeVerification: RcsNativeMappingVerification = RcsNativeMappingVerification.GoogleConversationAmbiguous,
        private val target: RcsNativeTarget = RcsNativeTarget.Found("google", "token"),
        private val bindFactsResult: Boolean = true,
        private val prepareFailure: Boolean = false,
        private val beginFailure: Boolean = false,
        private val refusalRecorded: Boolean = true,
        private val acknowledged: Boolean = true,
        private val groupVerification: RcsNativeGroupVerification = RcsNativeGroupVerification.Proven,
        private val beginMembersChanged: Boolean = false,
        private val proved: Boolean = true,
        private val groupRouteCurrent: Boolean = true,
        private val beforeEffectRecorded: Boolean = true,
        private val targetVerification: RcsNativeMappingVerification = RcsNativeMappingVerification.Mapped,
        private val prepareRuleHeld: Boolean = false,
        private val beginRuleHeld: Boolean = false,
        private val carrierRouteRuleHeld: Boolean = false,
        private val events: MutableList<String> = mutableListOf(),
    ) : RcsNativeCoreLease {
        var carrierRouteCurrent = false
        var prepareCalls = 0
        val carrierRouteVerified = mutableListOf<Pair<String, String>>()
        override fun verifyGroupCarrierRoute(commandId: String, exactObservationJson: String): Boolean {
            if (carrierRouteRuleHeld) throw RcsNativeRuleHeld()
            carrierRouteVerified += commandId to exactObservationJson
            return carrierRouteCurrent
        }
        var classifiedSnapshot = ""; val verified = mutableListOf<String>(); val groupRouteVerified = mutableListOf<String>(); val groupVerified = mutableListOf<String>(); var begun = ""; var coreCalls = 0; var closes = 0; var preparationCloses = 0; var committedCloses = 0; var refusalRecords = 0; var outcomeUnknownRecords = 0; var beginCalls = 0; var acknowledgements = 0; var beforeEffectCalls = 0
        val refusalMembersChangedLog = mutableListOf<Boolean>()
        override fun provedGroupMemberRevision(conversationId: String): ULong? = if (proved) PROVED_REVISION else null
        override fun verifyGroupRoute(exactObservationJson: String): Boolean { groupRouteVerified += exactObservationJson; coreCalls++; return groupRouteCurrent }
        override fun classifyGroupTarget(conversationId: String, exactSnapshotJson: String): RcsNativeTarget = target.also { classifiedSnapshot = exactSnapshotJson; coreCalls++ }
        override fun verifyGroupObservation(exactObservationJson: String): RcsNativeGroupVerification { groupVerified += exactObservationJson; coreCalls++; return groupVerification }
        override fun nextContextTuple(runIncarnation: String, runGeneration: ULong, streamEpoch: ULong, pairingEvidenceId: String) = RcsNativeContextTuple(1u, 1u, 1u).also { coreCalls++ }
        override fun nextMappingRevision(conversationId: String) = 1uL.also { coreCalls++ }
        val routeVerified = mutableListOf<String>(); val sendVerified = mutableListOf<Pair<String, String>>()
        override fun verifyMapping(exactObservationJson: String): RcsNativeMappingVerification { verified += exactObservationJson; routeVerified += exactObservationJson; coreCalls++; return routeVerification }
        override fun verifySendMapping(commandId: String, exactObservationJson: String): RcsNativeMappingVerification { verified += exactObservationJson; sendVerified += commandId to exactObservationJson; coreCalls++; return targetVerification }
        override fun classifyTarget(conversationId: String, recipient: String, exactSnapshotJson: String) = target.also { classifiedSnapshot = exactSnapshotJson; coreCalls++ }
        override fun prepare(commandId: String, nowMs: Long): RcsNativePreparation {
            prepareCalls++
            coreCalls++; if (prepareFailure) throw IllegalStateException("prepare")
            if (prepareRuleHeld) throw RcsNativeRuleHeld()
            return object : RcsNativePreparation(FACTS, { observation, _ ->
                beginCalls++
                begun = observation
                if (beginFailure) throw IllegalStateException("begin")
                if (beginRuleHeld) RcsNativeBeginResult.RuleHeld
                else if (beginMembersChanged) RcsNativeBeginResult.MembersChanged
                else RcsNativeBeginResult.Committed(object : RcsNativeCommittedHandle(COMMIT, "core-tmp", "google") { override fun close() { committedCloses++; events += "committed_close" } })
            }) { override fun close() { preparationCloses++; events += "preparation_close" } }
        }
        override fun recordTransportAcknowledged(tmpId: String, googleConversationId: String) = acknowledged.also { acknowledgements++ }
        override fun recordSubmitted(tmpId: String, googleConversationId: String) = true
        override fun recordPreEffectRefusal(membersChanged: Boolean) = refusalRecorded.also {
            refusalRecords++
            refusalMembersChangedLog += membersChanged
        }
        override fun recordOutcomeUnknown() = true.also { outcomeUnknownRecords++ }
        override fun beforeEffect() = beforeEffectRecorded.also { beforeEffectCalls++ }
        override fun close() { closes++; events += "lease_close" }
    }

    private class FakeRouteChangeRevoker : RcsNativeRouteChangeRevoker {
        private var revoke: (() -> Unit)? = null
        var closes = 0
        override fun register(boundRoute: RcsNativeRouteEvidence, revokeTicket: () -> Unit): AutoCloseable {
            revoke = revokeTicket
            return AutoCloseable { closes++ }
        }
        fun fire() = revoke?.invoke()
    }

    private companion object {
        val PROVED_REVISION = 7uL
        val COMMAND = RcsNativeCommand("command", "conversation", "+15550000")
        val ROUTE = RcsNativeRouteEvidence("route", 1, "+15551111", RcsNativeOwnNumberSource.SubscriptionManagerPhoneNumber, "US", 99)
        const val CANDIDATE = " { \\\"candidate\\\" : \\\"x\\\\\\\"y\\\" } "
        const val ROUTE_OBSERVATION = " { \\\"route\\\" : [ 1 ] } "
        const val FULL_OBSERVATION = " { \\\"full\\\" : \\\"x\\\\\\\"y\\\" } "
        const val FACTS = " { \\\"facts\\\" : \\\"x\\\\\\\"y\\\" } "
        const val COMMIT = " { \\\"tmp_id\\\" : \\\"core-tmp\\\", \\\"message_body\\\" : \\\"core body\\\" } "
    }
}
