package dev.peppy.mobile.googlemessages

import dev.peppy.mobile.diagnostics.SyncDiagnostics
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeRcsBootstrapResolution
import uniffi.peppy_mobile_bindings.NativeRcsCreateAndClaimStatus
import uniffi.peppy_mobile_bindings.NativeRcsCreateAndClaimVerdict
import uniffi.peppy_mobile_bindings.NativeRcsLinkOwnershipClaimOutcome
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerification
import uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict
import uniffi.peppy_mobile_bindings.NativeRcsReactionEntry

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class RcsLinkBootstrapTest {
    @Test fun `untargeted empty owned and stopped runs record their reasons`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            assertEquals(RcsBootstrapResult.COMPLETE, Fixture(emptyList()).bootstrap().run())
            val owned = Fixture(listOf(candidate("google-a", "+15550000001")), owned = setOf("google-a"))
            assertEquals(RcsBootstrapResult.COMPLETE, owned.bootstrap().run())
            assertEquals(RcsBootstrapResult.STOPPED, Fixture(emptyList()).bootstrap(current = { false }).run())
            assertEquals(RcsBootstrapResult.STOPPED, Fixture(emptyList()).bootstrap(current = { false }).run("google-a"))
            assertEquals(RcsBootstrapResult.TRANSIENT, Fixture(emptyList()).bootstrap().run("google-a"))
            assertEquals(RcsBootstrapResult.COMPLETE, owned.bootstrap().run("google-a"))
        }
        assertEquals(listOf("event=27 session=1 timestamp_ms=10 trace=0 29=415",
            "event=27 session=1 timestamp_ms=10 trace=0 29=417",
            "event=27 session=1 timestamp_ms=10 trace=0 29=416"), records)
    }

    @Test fun `untargeted stops within and after the loop are recorded`() {
        fun reasons(current: () -> Boolean): List<String> {
            val records = mutableListOf<String>()
            val fixture = Fixture(listOf(candidate("google-a", "+15550000001")))
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
                assertEquals(RcsBootstrapResult.STOPPED, fixture.bootstrap(current).run())
            }
            return records.filter { it.endsWith("29=416") }
        }
        var calls = 0
        assertEquals(1, reasons { ++calls == 1 }.size)
        calls = 0
        assertEquals(1, reasons { ++calls <= 2 }.size)
    }

    @Test fun `stopping mid loop still publishes and uploads a committed creation`() {
        val fixture = Fixture(
            listOf(candidate("google-a", "+15550000001"), candidate("google-b", "+15550000002")),
            resolution = { NativeRcsBootstrapResolution.Create },
        )
        var checks = 0
        assertEquals(RcsBootstrapResult.STOPPED, fixture.bootstrap { ++checks <= 2 }.run())
        assertEquals(listOf("publish", "upload"), fixture.wakes)
        assertEquals(listOf(listOf("conv-new")), fixture.published)
    }

    @Test fun `ready run resolves observes verifies claims publishes and sweeps in order`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")))

        fixture.bootstrap().run()

        assertEquals(
            listOf("snapshot", "lifecycle", "owned", "resolve:google-a", "tuple", "revision:conv-google-a", "observe:google-a", "verify", "claim:google-a", "sweep:google-a", "publish:[conv-google-a]"),
            fixture.events,
        )
        val claim = JSONObject(fixture.claims.single())
        assertFalse(claim.has("historyCursor"))
        assertFalse(claim.has("cursorObservedAtMs"))
        assertEquals(5L, claim.getLong("expectedLifecycleGeneration"))
        assertEquals(3L, claim.getLong("mappingRevision"))
        assertFalse(claim.has("backfillFromMs"))
    }

    @Test fun `bootstrap records resolution verification and claim diagnostics`() {
        fun reasons(fixture: Fixture): List<String> {
            val records = mutableListOf<String>()
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) { fixture.bootstrap().run() }
            return records.map { it.substringAfterLast("29=") }
        }
        val one = listOf(candidate("google-a", "+15550000001"))

        assertEquals(listOf("186"), reasons(Fixture(candidates = one, complete = false)))
        assertEquals(listOf("234"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.Missing })))
        assertEquals(listOf("235"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.Ambiguous })))
        assertEquals(listOf("236"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.Uncertain })))
        assertEquals(listOf("237"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.InvalidIdentity })))
        assertEquals(listOf("238"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.AlreadyMappedElsewhere })))
        assertEquals(listOf("478"), reasons(Fixture(candidates = one, resolution = { NativeRcsBootstrapResolution.Unanchored })))
        assertEquals(listOf("194"), reasons(Fixture(candidates = one).apply { observeFailure = setOf("google-a") }))
        assertEquals(listOf("240", "196"), reasons(Fixture(candidates = one).apply {
            verifyOutcome = { NativeRcsMappingVerdict(NativeRcsMappingVerification.REFUSED, "stale_observation") }
        }))
        assertEquals(listOf("196"), reasons(Fixture(candidates = one).apply {
            verifyOutcome = { NativeRcsMappingVerdict(NativeRcsMappingVerification.REFUSED, null) }
        }))
        assertEquals(listOf("197"), reasons(Fixture(candidates = one).apply { claimFailure = setOf("google-a") }))
        assertEquals(listOf("239"), reasons(Fixture(candidates = one)))
    }

    @Test fun `owned conversations are skipped without consuming the per run cap`() {
        val owned = (0 until 50).map { "owned-$it" }
        val fresh = (0 until 45).map { "fresh-$it" }
        val fixture = Fixture(
            candidates = (owned + fresh).mapIndexed { index, id -> candidate(id, "+1555000%04d".format(index)) },
            owned = owned.toSet(),
        )

        fixture.bootstrap().run()

        assertEquals(40, fixture.resolved.size)
        assertEquals(fresh.take(40), fixture.resolved)
    }

    @Test fun `next run continues after the last attempted candidate and wraps`() {
        val ids = (0 until 45).map { "google-$it" }
        val fixture = Fixture(
            candidates = ids.mapIndexed { index, id -> candidate(id, "+1555000%04d".format(index)) },
            resolution = { NativeRcsBootstrapResolution.Uncertain },
        )
        val bootstrap = fixture.bootstrap()

        bootstrap.run()
        fixture.resolved.clear()
        bootstrap.run()

        assertEquals(ids.drop(40) + ids.take(35), fixture.resolved)
    }

    @Test fun `untargeted deterministic unresolved resolutions are cooled down without repeating diagnostics or resolve calls`() {
        val cases = listOf(
            NativeRcsBootstrapResolution.Missing to "234",
            NativeRcsBootstrapResolution.Ambiguous to "235",
            NativeRcsBootstrapResolution.InvalidIdentity to "237",
            NativeRcsBootstrapResolution.AlreadyMappedElsewhere to "238",
            NativeRcsBootstrapResolution.Unanchored to "478",
        )
        for ((outcome, expectedCode) in cases) {
            val fixture = Fixture(
                candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 500L)),
                resolution = { outcome },
            )
            val bootstrap = fixture.bootstrap()
            val firstRecords = mutableListOf<String>()
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, firstRecords::add) {
                assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            }
            assertEquals(listOf("google-a"), fixture.resolved)
            assertEquals(1, fixture.resolveCalls)
            assertEquals(listOf(expectedCode), firstRecords.map { it.substringAfterLast("29=") })

            fixture.resolved.clear()
            fixture.resolveCalls = 0
            fixture.nowMs += RcsLinkBootstrap.UNRESOLVED_COOLDOWN_MS - 1L
            val secondRecords = mutableListOf<String>()
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, secondRecords::add) {
                assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run())
            }
            assertTrue("expected no resolve for $outcome", fixture.resolved.isEmpty())
            assertEquals(0, fixture.resolveCalls)
            assertTrue("expected no diagnostics for cooled-down $outcome, got $secondRecords", secondRecords.isEmpty())
        }
    }

    @Test fun `cooldown invalidates on lastMessageMs advance number change clock expiry and explicit cache invalidation`() {
        // Advancing lastMessageMs
        run {
            val fixture = Fixture(
                candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
                resolution = { NativeRcsBootstrapResolution.Missing },
            )
            val bootstrap = fixture.bootstrap()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            fixture.resolved.clear()
            fixture.candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 200L))
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals(listOf("google-a"), fixture.resolved)
        }

        // Changing number
        run {
            val fixture = Fixture(
                candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
                resolution = { NativeRcsBootstrapResolution.Missing },
            )
            val bootstrap = fixture.bootstrap()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            fixture.resolved.clear()
            fixture.candidates = listOf(candidate("google-a", "+15550000002", lastMessageMs = 100L))
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals(listOf("google-a"), fixture.resolved)
        }

        // Advancing clock past UNRESOLVED_COOLDOWN_MS
        run {
            val fixture = Fixture(
                candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
                resolution = { NativeRcsBootstrapResolution.Missing },
            )
            val bootstrap = fixture.bootstrap()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            fixture.resolved.clear()
            fixture.nowMs += RcsLinkBootstrap.UNRESOLVED_COOLDOWN_MS
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals(listOf("google-a"), fixture.resolved)
        }

        // Calling invalidateUnresolvedCache()
        run {
            val fixture = Fixture(
                candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
                resolution = { NativeRcsBootstrapResolution.Missing },
            )
            val bootstrap = fixture.bootstrap()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            fixture.resolved.clear()
            bootstrap.invalidateUnresolvedCache()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals(listOf("google-a"), fixture.resolved)
        }
    }

    @Test fun `invalidation during in flight resolve prevents caching stale unresolved entry`() {
        lateinit var bootstrap: RcsLinkBootstrap
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
            resolution = {
                bootstrap.invalidateUnresolvedCache()
                NativeRcsBootstrapResolution.Missing
            },
        )
        bootstrap = fixture.bootstrap()

        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        fixture.resolved.clear()
        fixture.resolution = { NativeRcsBootstrapResolution.Missing }
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(listOf("google-a"), fixture.resolved)
    }

    @Test fun `targeted run always bypasses cooldown and clears cooldown when claimed`() {
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
            resolution = { NativeRcsBootstrapResolution.Missing },
        )
        val bootstrap = fixture.bootstrap()

        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run())
        assertTrue(fixture.resolved.isEmpty())

        // Targeted run still resolves immediately while in cooldown.
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run(targetGoogleId = "google-a"))
        assertEquals(listOf("google-a"), fixture.resolved)

        // Targeted run claims and removes the candidate from cooldown.
        fixture.resolved.clear()
        fixture.resolution = { NativeRcsBootstrapResolution.Resolved("conv-$it") }
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run(targetGoogleId = "google-a"))
        assertEquals(listOf("google-a"), fixture.resolved)
        assertEquals(1, fixture.claims.size)

        // Even if unowned again at the same timestamp, the cleared cooldown does not suppress untargeted resolution.
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run())
        assertEquals(listOf("google-a"), fixture.resolved)
    }

    @Test fun `uncertain and transient attempt failures are not cooled down`() {
        val failureCases: List<Pair<String, (Fixture) -> Unit>> = listOf(
            "uncertain" to { f -> f.resolution = { NativeRcsBootstrapResolution.Uncertain } },
            "tuple" to { f -> f.tupleFailure = true },
            "revision" to { f -> f.revisionFailure = true },
            "route" to { f -> f.routeFailure = true },
            "observe" to { f -> f.observeFailure = setOf("google-a") },
            "verify_throws" to { f -> f.verifyFailure = true },
            "verify_refused" to { f -> f.verifyOutcome = { NativeRcsMappingVerdict(NativeRcsMappingVerification.REFUSED, "stale_observation") } },
            "claim_throws" to { f -> f.claimFailure = setOf("google-a") },
            "claim_refused" to { f -> f.claimOutcome = NativeRcsLinkOwnershipClaimOutcome.REFUSED },
        )
        for ((name, configure) in failureCases) {
            val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)))
            configure(fixture)
            val bootstrap = fixture.bootstrap()

            assertEquals("first run for $name", RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals("first resolve for $name", listOf("google-a"), fixture.resolved)

            fixture.resolved.clear()
            assertEquals("second run for $name", RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals("second resolve for $name should not be cooled down", listOf("google-a"), fixture.resolved)
        }
    }

    @Test fun `unresolved cooldown evicts oldest entries past MAX_UNRESOLVED_MEMO`() {
        val total = RcsLinkBootstrap.MAX_UNRESOLVED_MEMO + 1
        val ids = (0 until total).map { "google-%04d".format(it) }
        val fixture = Fixture(
            candidates = ids.mapIndexed { index, id ->
                candidate(id, "+1555%07d".format(index), lastMessageMs = (total - index).toLong())
            },
            resolution = { NativeRcsBootstrapResolution.Missing },
        )
        val bootstrap = fixture.bootstrap()

        // Process all MAX_UNRESOLVED_MEMO + 1 candidates in bounded batches of 40.
        repeat((total + 39) / 40) {
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        }
        assertEquals(ids, fixture.resolved)

        // Entry 0 was evicted when entry 512 was inserted; entries 1..512 remain cooled down.
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(listOf(ids.first()), fixture.resolved)
    }

    @Test fun `refusals and failures at every step are contained and later candidates still claim`() {
        val fixture = Fixture(
            candidates = listOf(
                candidate("missing", "+15550000001"),
                candidate("observe-fails", "+15550000002"),
                candidate("verify-refused", "+15550000003"),
                candidate("claim-throws", "+15550000004"),
                candidate("good", "+15550000005"),
            ),
            resolution = { id -> if (id == "missing") NativeRcsBootstrapResolution.Ambiguous else NativeRcsBootstrapResolution.Resolved("conv-$id") },
        ).apply {
            observeFailure = setOf("observe-fails")
            verifyOutcome = { proof -> NativeRcsMappingVerdict(if (proof == "proof-verify-refused") NativeRcsMappingVerification.REFUSED else NativeRcsMappingVerification.MAPPED, null) }
            claimFailure = setOf("claim-throws")
        }

        fixture.bootstrap().run()

        assertEquals(listOf("conv-good"), fixture.published.single())
        assertEquals(listOf("good"), fixture.swept)
    }

    @Test fun `full bootstrap remains transient when any candidate is transient`() {
        val fixture = Fixture(
            candidates = listOf(candidate("uncertain", "+15550000001"), candidate("good", "+15550000002")),
            resolution = { id -> if (id == "uncertain") NativeRcsBootstrapResolution.Uncertain else NativeRcsBootstrapResolution.Resolved("conv-$id") },
        )

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run())
        assertEquals(listOf("conv-good"), fixture.published.single())
    }

    @Test fun `full run whose claimed recovery is incomplete is transient`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001"))).apply {
            recovery = { RcsRecoveryResult.INCOMPLETE }
        }

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run())
        assertEquals(listOf("conv-google-a"), fixture.published.single())
    }

    @Test fun `full run whose claimed recovery is aborted is transient`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001"))).apply {
            recovery = { RcsRecoveryResult.ABORTED }
        }

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run())
    }

    @Test fun `full run cancelled during the last candidate is stopped`() {
        var cancelled = false
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001"), candidate("google-b", "+15550000002")),
        ).apply {
            recovery = { id ->
                if (id == "google-b") cancelled = true
                RcsRecoveryResult.COMPLETE
            }
        }

        assertEquals(RcsBootstrapResult.STOPPED, fixture.bootstrap(current = { !cancelled }).run())
        assertEquals(listOf("google-a", "google-b"), fixture.swept)
    }

    @Test fun `full run with all recoveries complete is complete`() {
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001"), candidate("google-b", "+15550000002")),
        )

        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())
    }

    @Test fun `ineligible group self and incomplete snapshots are never attempted`() {
        val fixture = Fixture(
            candidates = listOf(
                candidate("group", "+15550000001").put("group", true),
                candidate("ineligible", "+15550000002").put("classification", "unknown"),
                JSONObject().put("google_conversation_id", "two-visible").put("classification", "eligible").put("participants", JSONArray()
                    .put(participant("+15550000003")).put(participant("+15550000004"))),
            ),
        )
        fixture.bootstrap().run()
        assertTrue(fixture.resolved.isEmpty())

        val incomplete = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), complete = false)
        incomplete.bootstrap().run()
        assertEquals(listOf("snapshot"), incomplete.events)
    }

    @Test fun `targeted run passes backfill claims only the target and completes after a complete recovery`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001"), candidate("google-b", "+15550000002")))

        val result = fixture.bootstrap().run(targetGoogleId = "google-b")

        assertEquals(RcsBootstrapResult.COMPLETE, result)
        assertEquals(listOf("google-b"), fixture.resolved)
        assertFalse(JSONObject(fixture.claims.single()).has("backfillFromMs"))
        assertEquals(listOf("google-b"), fixture.swept)
    }

    @Test fun `targeted claim whose recovery is incomplete is transient`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001"))).apply {
            recovery = { RcsRecoveryResult.INCOMPLETE }
        }

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run(targetGoogleId = "google-a"))
    }

    @Test fun `targeted run whose claim is aborted during recovery is transient`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001"))).apply {
            recovery = { RcsRecoveryResult.ABORTED }
        }

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run(targetGoogleId = "google-a"))
    }

    @Test fun `targeted run that cannot resolve or claim is transient`() {
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001")),
            resolution = { NativeRcsBootstrapResolution.Missing },
        )

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run(targetGoogleId = "google-a"))
        assertTrue(fixture.claims.isEmpty())
    }

    @Test fun `targeted target absent from a complete snapshot is transient`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")))

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run(targetGoogleId = "google-z"))
    }

    @Test fun `targeted incomplete snapshot and failed observation are transient`() {
        val incomplete = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), complete = false)
        assertEquals(RcsBootstrapResult.TRANSIENT, incomplete.bootstrap().run(targetGoogleId = "google-a"))

        val observeFails = Fixture(candidates = listOf(candidate("google-a", "+15550000001"))).apply { observeFailure = setOf("google-a") }
        assertEquals(RcsBootstrapResult.TRANSIENT, observeFails.bootstrap().run(targetGoogleId = "google-a"))
    }

    @Test fun `targeted run for an already owned conversation sweeps it instead of claiming`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), owned = setOf("google-a"))

        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run(targetGoogleId = "google-a"))

        assertEquals(listOf("google-a"), fixture.swept)
        assertTrue(fixture.resolved.isEmpty())
    }

    @Test fun `a stale lease stops the run before any core or Go work`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")))

        assertEquals(RcsBootstrapResult.STOPPED, fixture.bootstrap(current = { false }).run(targetGoogleId = "google-a"))

        assertTrue(fixture.events.isEmpty())
    }

    @Test fun `untargeted create probes the gap page, claims, and wakes upload only after publish`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create })

        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())

        assertEquals(listOf("google-a"), fixture.gapCalls)
        assertTrue(fixture.events.indexOf("gap:google-a") < fixture.events.indexOf("observe:google-a"))
        assertEquals(listOf("create:google-a"), fixture.events.filter { it.startsWith("create:") })
        assertEquals(listOf("publish", "upload"), fixture.wakes)
        assertEquals(listOf(listOf("conv-new")), fixture.published)
        assertTrue(fixture.swept.isEmpty())
    }

    @Test fun `created sweeps only when more recovery or first page signals are pending`() {
        val pending = listOf(
            Triple(true, RECORD_PAGE, listOf("google-a")),
            Triple(false, PAGE_WITH_SIGNAL, listOf("google-a")),
            Triple(false, RECORD_PAGE, emptyList<String>()),
        )
        for ((needsMoreRecovery, page, expectedSwept) in pending) {
            val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
                gapPage = { page }
                createVerdict = { createdVerdict(needsMoreRecovery = needsMoreRecovery) }
            }
            fixture.bootstrap().run()
            assertEquals("needsMoreRecovery=$needsMoreRecovery page=$page", expectedSwept, fixture.swept)
        }
    }

    @Test fun `created with media needed requests media receive`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            createVerdict = { createdVerdict(mediaReceiveNeeded = true) }
        }

        fixture.bootstrap().run()

        assertTrue(fixture.wakes.contains("media"))
    }

    @Test fun `empty gap page without a live trigger cools down and skips tuple and observe`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPage = { EMPTY_PAGE }
        }
        val bootstrap = fixture.bootstrap()

        val (first, firstCodes) = runWithDiagnostics(bootstrap)
        assertEquals(RcsBootstrapResult.TRANSIENT, first)
        assertEquals(listOf("482"), firstCodes.takeLast(1))
        assertTrue(fixture.events.none { it == "tuple" || it == "observe:google-a" })

        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run())
        assertTrue(fixture.resolved.isEmpty())
    }

    @Test fun `dormant cools down while deferred does not`() {
        val dormant = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Dormant })
        val dormantBootstrap = dormant.bootstrap()
        val (dormantFirst, dormantCodes) = runWithDiagnostics(dormantBootstrap)
        assertEquals(RcsBootstrapResult.TRANSIENT, dormantFirst)
        assertEquals(listOf("481"), dormantCodes)
        dormant.resolved.clear()
        assertEquals(RcsBootstrapResult.COMPLETE, dormantBootstrap.run())
        assertTrue(dormant.resolved.isEmpty())

        val deferred = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Deferred })
        val deferredBootstrap = deferred.bootstrap()
        val (deferredFirst, deferredCodes) = runWithDiagnostics(deferredBootstrap)
        assertEquals(RcsBootstrapResult.TRANSIENT, deferredFirst)
        assertEquals(listOf("480"), deferredCodes)
        deferred.resolved.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, deferredBootstrap.run())
        assertEquals(listOf("google-a"), deferred.resolved)
    }

    @Test fun `untargeted creations are capped per run without cooling down or advancing past the capped candidates`() {
        val ids = (0 until 7).map { "google-$it" }
        val fixture = Fixture(
            candidates = ids.mapIndexed { index, id -> candidate(id, "+1555000%04d".format(index)) },
            resolution = { NativeRcsBootstrapResolution.Create },
        ).apply {
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.NOT_READY, conversationId = null) }
        }
        val bootstrap = fixture.bootstrap()

        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(ids.take(5), fixture.gapCalls)

        fixture.gapCalls.clear()
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(listOf("google-5", "google-6", "google-0", "google-1", "google-2"), fixture.gapCalls)
        assertEquals(listOf("google-5", "google-6", "google-0", "google-1", "google-2", "google-3", "google-4"), fixture.resolved)
    }

    @Test fun `targeted retry does not change untargeted continuation`() {
        val ids = (0 until 7).map { "google-$it" }
        val fixture = Fixture(
            ids.mapIndexed { index, id -> candidate(id, "+1555000%04d".format(index)) },
            resolution = { NativeRcsBootstrapResolution.Create },
        ).apply {
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.NOT_READY, conversationId = null) }
        }
        val bootstrap = fixture.bootstrap()
        bootstrap.run()
        bootstrap.run("google-0")
        fixture.gapCalls.clear()
        bootstrap.run()
        assertEquals(ids.drop(5) + ids.take(3), fixture.gapCalls)
    }

    @Test fun `live trigger reaches resolution and create, then clears once created`() {
        val record = """{"google_message_id":"live-1"}"""
        val fixture = Fixture(
            candidates = listOf(candidate("google-a", "+15550000001", lastMessageMs = 100L)),
            resolution = { NativeRcsBootstrapResolution.Create },
        ).apply { triggers["google-a"] = LiveTriggerRecord(777L, record) }

        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())

        val input = fixture.candidateInputs.single()
        assertEquals(777L, input.liveTriggerSentAtMs)
        assertEquals(100L, input.lastMessageMs)
        assertEquals(record, JSONObject(fixture.createRequests.single()).getString("liveRecordJson"))
        assertTrue(fixture.events.contains("clear:google-a"))
        assertTrue(fixture.triggers.isEmpty())
    }

    @Test fun `not ready create keeps the live trigger`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            triggers["google-a"] = LiveTriggerRecord(777L, """{"google_message_id":"live-1"}""")
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.NOT_READY, conversationId = null) }
        }

        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run())

        assertTrue(fixture.triggers.containsKey("google-a"))
        assertTrue(fixture.events.none { it == "clear:google-a" })
    }

    @Test fun `already resolved create verifies and claims the existing conversation`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.ALREADY_RESOLVED, conversationId = "conv-existing") }
        }

        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())

        assertTrue(fixture.events.contains("verify"))
        assertEquals("conv-existing", JSONObject(fixture.claims.single()).getString("conversationId"))
        assertEquals(listOf(listOf("conv-existing")), fixture.published)
    }

    @Test fun `permanently refused create cools down on an untargeted run`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.REFUSED, conversationId = null, refusalCode = "mapping_conflict") }
        }
        val bootstrap = fixture.bootstrap()

        val (first, codes) = runWithDiagnostics(bootstrap)
        assertEquals(RcsBootstrapResult.TRANSIENT, first)
        assertEquals("196", codes.last())
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run())
        assertTrue(fixture.resolved.isEmpty())
    }

    @Test fun `transiently refused create does not cool down`() {
        val fixture = Fixture(candidates = listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.REFUSED, conversationId = null, refusalCode = "gateway_unavailable") }
        }
        val bootstrap = fixture.bootstrap()

        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        fixture.resolved.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(listOf("google-a"), fixture.resolved)
    }

    @Test fun `ineligible and ambiguous refusals retain live trigger and remain retryable`() {
        for (code in listOf("ineligible_conversation", "google_conversation_ambiguous")) {
            val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
                triggers["google-a"] = LiveTriggerRecord(777L, """{"google_message_id":"live-1"}""")
                createVerdict = { createdVerdict(status = NativeRcsCreateAndClaimStatus.REFUSED, conversationId = null, refusalCode = code) }
            }
            val bootstrap = fixture.bootstrap()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertTrue(fixture.triggers.containsKey("google-a"))
            fixture.resolved.clear()
            assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
            assertEquals(listOf("google-a"), fixture.resolved)
        }
    }

    @Test fun `empty pages are probed and earlier signals are preserved`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPageByCursor = { _, cursor ->
                if (cursor.isEmpty()) """{"code":"ok","records":[],"signals":[{"google_conversation_id":"google-a","sent_at_ms":123}],"has_more":true,"next_cursor":"next"}"""
                else RECORD_PAGE
            }
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())
        assertEquals(listOf("", "next"), fixture.gapCursors)
        val page = JSONObject(JSONObject(fixture.createRequests.single()).getString("firstPageJson"))
        assertEquals(123L, page.getJSONArray("signals").getJSONObject(0).getLong("sent_at_ms"))
        assertEquals(listOf("google-a"), fixture.swept)
    }

    @Test fun `probe cap does not cool down active empty pages`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPageByCursor = { _, cursor ->
                JSONObject().put("code", "ok").put("records", JSONArray()).put("has_more", true)
                    .put("newest_ms", nowMs).put("next_cursor", cursor + "x").toString()
            }
        }
        val bootstrap = fixture.bootstrap()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(3, fixture.gapCalls.size)
        fixture.gapCalls.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run())
        assertEquals(3, fixture.gapCalls.size)
    }

    @Test fun `owned target and newer mid-create trigger are delivered and cleared`() {
        val owned = Fixture(listOf(candidate("google-a", "+15550000001")), owned = setOf("google-a")).apply {
            triggers["google-a"] = LiveTriggerRecord(1L, "owned")
        }
        assertEquals(RcsBootstrapResult.COMPLETE, owned.bootstrap().run("google-a"))
        assertEquals(listOf("owned"), owned.delivered)
        assertTrue(owned.triggers.isEmpty())
        assertTrue(owned.events.indexOf("sweep:google-a") < owned.events.indexOf("deliver"))

        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            triggers["google-a"] = LiveTriggerRecord(1L, "old")
            createVerdict = {
                triggers["google-a"] = LiveTriggerRecord(2L, "new")
                createdVerdict()
            }
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())
        assertEquals(listOf("new"), fixture.delivered)
        assertTrue(fixture.triggers.isEmpty())
    }

    @Test fun `resolved claim delivers original and newer pending live records`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001"))).apply {
            triggers["google-a"] = LiveTriggerRecord(1L, "old")
            verifyOutcome = {
                triggers["google-a"] = LiveTriggerRecord(2L, "new")
                NativeRcsMappingVerdict(NativeRcsMappingVerification.MAPPED, null)
            }
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run())
        assertEquals(listOf("old", "new"), fixture.delivered)
        assertTrue(fixture.triggers.isEmpty())
        assertTrue(fixture.events.indexOf("sweep:google-a") < fixture.events.indexOf("deliver"))
    }

    @Test fun `owned delivery failure retains pending trigger`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), owned = setOf("google-a")).apply {
            triggers["google-a"] = LiveTriggerRecord(1L, "pending")
            deliveryAccepted = false
        }
        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run("google-a"))
        assertEquals("pending", fixture.triggers["google-a"]?.recordJson)
    }

    @Test fun `failed newer delivery after create remains pending and retries`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            triggers["google-a"] = LiveTriggerRecord(1L, "old")
            deliveryAccepted = false
            createVerdict = {
                triggers["google-a"] = LiveTriggerRecord(2L, "new")
                createdVerdict(needsMoreRecovery = true)
            }
        }
        assertEquals(RcsBootstrapResult.TRANSIENT, fixture.bootstrap().run("google-a"))
        assertEquals("new", fixture.triggers["google-a"]?.recordJson)
        assertEquals(listOf("google-a"), fixture.swept)
    }

    @Test fun `captured live reactions run after signal sweep and before newer live delivery`() {
        val reaction = JSONObject().put("emoji", "👍").put("is_self", true)
            .put("addresses", JSONArray()).put("unresolved_actors", 0)
        val record = JSONObject().put("google_conversation_id", "google-a").put("google_message_id", "m")
            .put("reactions", JSONArray().put(reaction))
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPage = { PAGE_WITH_SIGNAL }
            triggers["google-a"] = LiveTriggerRecord(1L, record.toString())
            createVerdict = {
                triggers["google-a"] = LiveTriggerRecord(2L, JSONObject(record.toString()).put("reactions", JSONArray()).toString())
                createdVerdict()
            }
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run("google-a"))
        assertEquals(1, fixture.reactionSets.single().size)
        assertTrue(fixture.events.indexOf("sweep:google-a") >= 0)
        assertTrue(fixture.events.indexOf("sweep:google-a") < fixture.events.indexOf("reactions"))
        assertTrue(fixture.events.indexOf("reactions") < fixture.events.indexOf("deliver"))
    }

    @Test fun `captured live reaction override runs after signal sweep without a newer trigger`() {
        val reaction = JSONObject().put("emoji", "👍").put("is_self", true)
            .put("addresses", JSONArray()).put("unresolved_actors", 0)
        val pageRecord = JSONObject().put("google_conversation_id", "google-a").put("google_message_id", "m")
            .put("reactions", JSONArray().put(reaction))
        val liveRecord = JSONObject().put("google_conversation_id", "google-a").put("google_message_id", "m")
            .put("reactions", JSONArray())
        val page = JSONObject().put("code", "ok")
            .put("records", JSONArray().put(pageRecord))
            .put("signals", JSONArray().put(JSONObject().put("google_conversation_id", "google-a")))
            .put("has_more", false)
            .toString()
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPage = { page }
            triggers["google-a"] = LiveTriggerRecord(1L, liveRecord.toString())
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run("google-a"))
        assertTrue(fixture.reactionSets.single().isEmpty())
        assertTrue(fixture.delivered.isEmpty())
        assertTrue(fixture.events.indexOf("sweep:google-a") >= 0)
        assertTrue(fixture.events.indexOf("sweep:google-a") < fixture.events.indexOf("reactions"))
    }

    @Test fun `cyclic probe clears continuation and deduplicates signals across pages`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPageByCursor = { _, cursor ->
                val next = when (cursor) { "" -> "1"; "1" -> "2"; "2" -> "3"; else -> "1" }
                JSONObject().put("code", "ok").put("records", JSONArray())
                    .put("signals", JSONArray().put(JSONObject().put("n", 1)).put(JSONObject().put("n", 1)))
                    .put("has_more", true).put("next_cursor", next).toString()
            }
        }
        val bootstrap = fixture.bootstrap()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        val field = RcsLinkBootstrap::class.java.getDeclaredField("probeContinuations").apply { isAccessible = true }
        val continuations = field.get(bootstrap) as Map<*, *>
        val continuation = checkNotNull(continuations["google-a"])
        val signals = continuation.javaClass.getDeclaredField("signals").apply { isAccessible = true }.get(continuation) as JSONArray
        assertEquals(1, signals.length())
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        assertTrue(continuations.isEmpty())
        assertEquals(listOf("", "1", "2", "3"), fixture.gapCursors)
        fixture.gapCursors.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        assertEquals("", fixture.gapCursors.first())
    }

    @Test fun `invalidation during probe prevents saving continuation`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create })
        val bootstrap = fixture.bootstrap()
        var invalidate = true
        fixture.gapPageByCursor = { _, cursor ->
            if (invalidate) {
                invalidate = false
                bootstrap.invalidateUnresolvedCache()
            }
            JSONObject().put("code", "ok").put("records", JSONArray()).put("has_more", true)
                .put("next_cursor", cursor + "x").toString()
        }
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        fixture.gapCursors.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        assertEquals("", fixture.gapCursors.first())
    }

    @Test fun `probe caps and deduplicates signals on the created page`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPage = {
                val signals = JSONArray()
                repeat(70) { signals.put(JSONObject().put("n", it)) }
                signals.put(JSONObject().put("n", 0))
                JSONObject(RECORD_PAGE).put("signals", signals).toString()
            }
        }
        assertEquals(RcsBootstrapResult.COMPLETE, fixture.bootstrap().run("google-a"))
        val signals = JSONObject(JSONObject(fixture.createRequests.single()).getString("firstPageJson")).getJSONArray("signals")
        assertEquals(64, signals.length())
    }

    @Test fun `capped probe resumes with all signals and activity change resets cursor`() {
        val fixture = Fixture(listOf(candidate("google-a", "+15550000001", 100L)), resolution = { NativeRcsBootstrapResolution.Create }).apply {
            gapPageByCursor = { _, cursor ->
                when (cursor) {
                    "" -> """{"code":"ok","records":[],"signals":[{"n":1}],"has_more":true,"next_cursor":"1"}"""
                    "1" -> """{"code":"ok","records":[],"signals":[{"n":2}],"has_more":true,"next_cursor":"2"}"""
                    "2" -> """{"code":"ok","records":[],"has_more":true,"next_cursor":"3"}"""
                    else -> RECORD_PAGE
                }
            }
        }
        val bootstrap = fixture.bootstrap()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        assertEquals(RcsBootstrapResult.COMPLETE, bootstrap.run("google-a"))
        assertEquals(listOf("", "1", "2", "3"), fixture.gapCursors)
        val signals = JSONObject(JSONObject(fixture.createRequests.single()).getString("firstPageJson")).getJSONArray("signals")
        assertEquals(1, signals.getJSONObject(0).getInt("n"))
        assertEquals(2, signals.getJSONObject(1).getInt("n"))
        assertEquals(listOf("google-a"), fixture.swept)

        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        fixture.candidates = listOf(candidate("google-a", "+15550000001", 101L))
        fixture.gapCursors.clear()
        assertEquals(RcsBootstrapResult.TRANSIENT, bootstrap.run("google-a"))
        assertEquals("", fixture.gapCursors.first())
    }

    @Test fun `live reaction set overrides page set without duplicate ingest`() {
        val reaction = JSONObject().put("emoji", "👍").put("is_self", true)
            .put("addresses", JSONArray()).put("unresolved_actors", 0)
        for ((pageReactions, liveReactions, expected) in listOf(
            Triple(JSONArray(), JSONArray().put(reaction), 1),
            Triple(JSONArray().put(reaction), JSONArray(), 0),
            Triple(JSONArray().put(reaction), null, 1),
        )) {
            val record = JSONObject().put("google_conversation_id", "google-a").put("google_message_id", "m")
            val fixture = Fixture(listOf(candidate("google-a", "+15550000001")), resolution = { NativeRcsBootstrapResolution.Create }).apply {
                gapPage = { JSONObject().put("code", "ok").put("records", JSONArray().put(JSONObject(record.toString()).put("reactions", pageReactions))).toString() }
                triggers["google-a"] = LiveTriggerRecord(1L, JSONObject(record.toString()).apply {
                    if (liveReactions != null) put("reactions", liveReactions)
                }.toString())
            }
            fixture.bootstrap().run()
            assertEquals(1, fixture.reactionSets.size)
            assertEquals(expected, fixture.reactionSets.single().size)
        }
    }

    private fun runWithDiagnostics(bootstrap: RcsLinkBootstrap): Pair<RcsBootstrapResult, List<String>> {
        val records = mutableListOf<String>()
        val result = SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) { bootstrap.run() }
        return result to records.map { it.substringAfterLast("29=") }
    }

    private class Fixture(
        var candidates: List<JSONObject>,
        var owned: Set<String> = emptySet(),
        private val complete: Boolean = true,
        var resolution: (String) -> NativeRcsBootstrapResolution = { NativeRcsBootstrapResolution.Resolved("conv-$it") },
    ) {
        val events = mutableListOf<String>()
        val resolved = mutableListOf<String>()
        var resolveCalls = 0
        val claims = mutableListOf<String>()
        val published = mutableListOf<List<String>>()
        val swept = mutableListOf<String>()
        var nowMs = 1_000L
        var tupleFailure = false
        var revisionFailure = false
        var routeFailure = false
        var observeFailure = emptySet<String>()
        var verifyFailure = false
        var claimFailure = emptySet<String>()
        var claimOutcome = NativeRcsLinkOwnershipClaimOutcome.CLAIMED
        var verifyOutcome: (String) -> NativeRcsMappingVerdict = {
            NativeRcsMappingVerdict(NativeRcsMappingVerification.MAPPED, null)
        }
        var recovery: (String) -> RcsRecoveryResult = { RcsRecoveryResult.COMPLETE }
        val gapCalls = mutableListOf<String>()
        val gapCursors = mutableListOf<String>()
        var gapPage: (String) -> String = { RECORD_PAGE }
        var gapPageByCursor: ((String, String) -> String)? = null
        var createVerdict: (String) -> NativeRcsCreateAndClaimVerdict = { createdVerdict() }
        val createRequests = mutableListOf<String>()
        val candidateInputs = mutableListOf<BootstrapCandidateInput>()
        val triggers = mutableMapOf<String, LiveTriggerRecord>()
        val wakes = mutableListOf<String>()
        val delivered = mutableListOf<String>()
        var deliveryAccepted = true
        val reactionSets = mutableListOf<List<NativeRcsReactionEntry>>()

        fun bootstrap(current: () -> Boolean = { true }) = RcsLinkBootstrap(
            core = object : RcsBootstrapCorePort {
                override fun ownedGoogleIds() = owned.also { events += "owned" }
                override fun resolve(candidates: List<Pair<String, String>>): List<NativeRcsBootstrapResolution> {
                    resolveCalls += 1
                    return candidates.map { (_, googleId) -> resolution(googleId).also {
                        events += "resolve:$googleId"
                        resolved += googleId
                    } }
                }
                override fun resolveCandidates(candidates: List<BootstrapCandidateInput>, nowMs: Long): List<NativeRcsBootstrapResolution> {
                    candidateInputs += candidates
                    return resolve(candidates.map { it.participantIdentity to it.googleConversationId })
                }
                override fun createAndClaim(requestJson: String, nowMs: Long): NativeRcsCreateAndClaimVerdict {
                    val googleId = JSONObject(requestJson).getString("observationJson").removePrefix("proof-")
                    events += "create:$googleId"
                    createRequests += requestJson
                    return createVerdict(requestJson)
                }
                override fun tuple(snapshot: JSONObject): RcsNativeContextTuple {
                    events += "tuple"
                    if (tupleFailure) error("synthetic tuple failure")
                    return RcsNativeContextTuple(1u, 2u, 4u)
                }
                override fun revision(conversationId: String): ULong {
                    events += "revision:$conversationId"
                    if (revisionFailure) error("synthetic revision failure")
                    return 3uL
                }
                override fun lifecycleGeneration() = 5uL.also { events += "lifecycle" }
                override fun verify(observation: String, nowMs: Long): NativeRcsMappingVerdict {
                    events += "verify"
                    if (verifyFailure) error("synthetic verify failure")
                    return verifyOutcome(observation)
                }
                override fun claim(json: String): NativeRcsLinkOwnershipClaimOutcome {
                    val googleId = JSONObject(json).getString("googleConversationId")
                    events += "claim:$googleId"
                    if (googleId in claimFailure) error("synthetic claim failure")
                    claims += json
                    return claimOutcome
                }
                override fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long): Boolean {
                    events += "reactions"
                    reactionSets += reactions
                    return true
                }
            },
            link = object : RcsBootstrapLinkPort {
                override fun candidateSnapshot(): String {
                    events += "snapshot"
                    return JSONObject()
                        .put("code", "conversation_candidate_snapshot")
                        .put("complete", complete)
                        .put("pairing_evidence_id", "evidence")
                        .put("conversations", JSONArray(candidates))
                        .toString()
                }

                override fun fetchGap(googleId: String, cursor: String): String {
                    events += "gap:$googleId"
                    gapCalls += googleId
                    gapCursors += cursor
                    return gapPageByCursor?.invoke(googleId, cursor) ?: gapPage(googleId)
                }

                override fun observe(request: String): String {
                    val googleId = JSONObject(request).getString("google_conversation_id")
                    events += "observe:$googleId"
                    if (googleId in observeFailure) error("synthetic Go failure")
                    return JSONObject()
                        .put("code", "ok")
                        .put("observation", "proof-$googleId")
                        .toString()
                }
            },
            routeReader = {
                if (routeFailure) error("synthetic route failure")
                RcsNativeRouteEvidence("route", 1, "+15550009999", RcsNativeOwnNumberSource.SubscriptionManagerPhoneNumber, "US", 800L)
            },
            clock = object : RcsBootstrapClock { override fun nowMs() = this@Fixture.nowMs },
            publish = { ids -> events += "publish:$ids"; published += ids.toList(); wakes += "publish" },
            sweep = { id -> events += "sweep:$id"; swept += id; recovery(id) },
            current = current,
            peekLiveTrigger = { googleId -> triggers[googleId] },
            clearLiveTrigger = { googleId, consumed ->
                events += "clear:$googleId"
                if (triggers[googleId] === consumed) triggers.remove(googleId)
            },
            requestMediaReceive = { wakes += "media" },
            requestUpload = { wakes += "upload" },
            requestReactionUpload = { wakes += "reaction_upload" },
            deliverOwnedLiveTrigger = { _, record -> events += "deliver"; delivered += record; deliveryAccepted },
        )
    }
}

private const val EMPTY_PAGE = """{"code":"ok","records":[],"signals":[],"has_more":false}"""
private const val RECORD_PAGE = """{"code":"ok","records":[{"google_message_id":"m-1"}],"signals":[],"has_more":false}"""
private const val PAGE_WITH_SIGNAL = """{"code":"ok","records":[{"google_message_id":"m-1"}],"signals":[{"google_conversation_id":"google-a"}],"has_more":false}"""

private fun createdVerdict(
    status: NativeRcsCreateAndClaimStatus = NativeRcsCreateAndClaimStatus.CREATED,
    conversationId: String? = "conv-new",
    needsMoreRecovery: Boolean = false,
    mediaReceiveNeeded: Boolean = false,
    refusalCode: String? = null,
) = NativeRcsCreateAndClaimVerdict(status, conversationId, 7uL, 1_000L, needsMoreRecovery, mediaReceiveNeeded, true, refusalCode)

private fun participant(number: String, self: Boolean = false) = JSONObject()
    .put("raw_number", number)
    .put("visible", true)
    .put("self", self)

private fun candidate(googleId: String, number: String, lastMessageMs: Long? = null) = JSONObject()
    .put("google_conversation_id", googleId)
    .put("classification", "eligible")
    .put("group", false)
    .put("participants", JSONArray().put(participant("+15550009999", self = true)).put(participant(number)))
    .apply { if (lastMessageMs != null) put("last_message_ms", lastMessageMs) }
