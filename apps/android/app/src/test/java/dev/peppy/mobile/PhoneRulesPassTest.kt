package dev.peppy.mobile

import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.gateway.PassRevokedRoster
import dev.peppy.mobile.gateway.RevokedRoster
import dev.peppy.mobile.gateway.retireRevokedForDispatch
import uniffi.peppy_mobile_bindings.NativeClientInterface
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import kotlinx.coroutines.CancellationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativePhoneRulesNotice
import uniffi.peppy_mobile_bindings.NativePhoneRulesReport

class PhoneRulesPassTest {
    @Test fun `a core failure republishing the capability is one phase failure with its mapped code`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            republishPhoneRulesCapability { throw MobileBindingsException.InvalidRequest() }
        }

        val fields = records.single().split(" ")
        assertTrue(fields.contains("event=${SyncTraceEvent.GATEWAY_PHASE.code}"))
        assertTrue(fields.contains("${SyncTraceField.PHASE.code}=${BackgroundDiagnostics.PHONE_RULES_PHASE}"))
        assertTrue(fields.contains("${SyncTraceField.SUCCESS.code}=0"))
        assertTrue(fields.contains("${SyncTraceField.CORE_ERROR.code}=3"))
    }

    @Test fun `a successful capability republication records nothing`() {
        var publications = 0
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            republishPhoneRulesCapability { publications++ }
        }

        assertEquals(1, publications)
        assertTrue(records.isEmpty())
    }

    @Test fun `a notice that fails to post does not drop the later notices and is recorded`() {
        val posted = mutableListOf<String>()
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            postPhoneRulesNotices(listOf(notice("first"), notice("second"))) { notice ->
                if (notice.pluginId == "first") throw IllegalStateException("post")
                posted += notice.pluginId
            }
        }

        assertEquals(listOf("second"), posted)
        val fields = records.single().split(" ")
        assertTrue(fields.contains("${SyncTraceField.CORE_ERROR.code}=10"))
    }

    @Test fun `a cancellation while posting a notice is not swallowed`() {
        val failure = runCatching {
            postPhoneRulesNotices(listOf(notice("only"))) { throw CancellationException("cancelled") }
        }.exceptionOrNull()

        assertTrue(failure is CancellationException)
    }

    @Test fun `the pass asks for another run only when it changed something and more remains`() {
        assertTrue(phoneRulesWantsAnotherPass(report(more = true, progressed = true)))
        assertFalse(phoneRulesWantsAnotherPass(report(more = true, progressed = false)))
        assertFalse(phoneRulesWantsAnotherPass(report(more = false, progressed = true)))
    }

    @Test fun `a non-binding failure republishing the capability is recorded with the other code and never escapes`() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            republishPhoneRulesCapability { throw IllegalStateException("bug") }
        }

        val fields = records.single().split(" ")
        assertTrue(fields.contains("${SyncTraceField.CORE_ERROR.code}=10"))
    }

    @Test fun `cancellation republishing the capability propagates`() {
        val failure = runCatching {
            republishPhoneRulesCapability { throw CancellationException("cancelled") }
        }.exceptionOrNull()

        assertTrue(failure is CancellationException)
    }

    @Test fun `the pass runs, posts its notices in order and reports whether another run is wanted`() {
        val posted = mutableListOf<String>()
        val more = phoneRulesPass(
            run = { report(more = true, progressed = true) },
            notices = { listOf(notice("first"), notice("second")) },
            post = { posted += it.pluginId },
        )

        assertTrue(more)
        assertEquals(listOf("first", "second"), posted)
    }

    @Test fun `a phone with no rule entries reads no roster and runs the rules pass as before`() {
        var reads = 0
        var rules = 0
        val more = phoneRulesPhase(
            hasEntries = { false },
            roster = { reads++; RevokedRoster.Unavailable },
            retire = { error("no revoked writer to retire") },
            rules = { rules++; true },
        )

        assertEquals(0, reads)
        assertEquals(1, rules)
        assertTrue(more)
    }

    @Test fun `entries with an empty roster read it once, retire nothing and run the rules pass`() {
        var reads = 0
        val roster = PassRevokedRoster { reads++; RevokedRoster.Checked(emptyList()) }
        var retirements = 0
        var rules = 0
        phoneRulesPhase(
            hasEntries = { true },
            roster = roster::get,
            retire = { retirements++ },
            rules = { rules++; false },
        )

        assertEquals(1, reads)
        assertEquals(0, retirements)
        assertEquals(1, rules)
    }

    @Test fun `a pass cancelled during the roster request retires nothing and runs no rules`() {
        var permitted = true
        var retirements = 0
        var rules = 0
        val failure = runCatching {
            phoneRulesPhase(
                hasEntries = { true },
                roster = {
                    permitted = false
                    RevokedRoster.Checked(listOf("writer"))
                },
                retire = { retirements++ },
                permitted = { permitted },
                rules = { rules++; true },
            )
        }.exceptionOrNull()

        assertTrue(failure is CancellationException)
        assertEquals(0, retirements)
        assertEquals(0, rules)
    }

    @Test fun `a pass cancelled after retirement runs no rules`() {
        var permitted = true
        var rules = 0
        val failure = runCatching {
            phoneRulesPhase(
                hasEntries = { true },
                roster = { RevokedRoster.Checked(listOf("writer")) },
                retire = { permitted = false },
                permitted = { permitted },
                rules = { rules++; true },
            )
        }.exceptionOrNull()

        assertTrue(failure is CancellationException)
        assertEquals(0, rules)
    }

    @Test fun `a cancelled pass with an unreadable roster is cancelled, not recorded as unavailable`() {
        val failure = runCatching {
            phoneRulesPhase(
                hasEntries = { true },
                roster = { RevokedRoster.Unavailable },
                retire = { error("unused") },
                permitted = { false },
                rules = { error("unused") },
            )
        }.exceptionOrNull()

        assertTrue(failure is CancellationException)
    }

    @Test fun `entries with a revoked writer read, then retire, then run the rules pass`() {
        val events = mutableListOf<String>()
        val roster = PassRevokedRoster { events += "read"; RevokedRoster.Checked(listOf("writer")) }
        phoneRulesPhase(
            hasEntries = { true },
            roster = roster::get,
            retire = { events += "retire:${it.single()}" },
            rules = { events += "rules"; false },
        )

        assertEquals(listOf("read", "retire:writer", "rules"), events)
    }

    @Test fun `an unreadable roster with entries skips the rules pass and fails the phase`() {
        var retirements = 0
        var rules = 0
        val failure = runCatching {
            phoneRulesPhase(
                hasEntries = { true },
                roster = { RevokedRoster.Unavailable },
                retire = { retirements++ },
                rules = { rules++; true },
            )
        }.exceptionOrNull()

        assertTrue(failure is PhoneRulesRosterUnavailable)
        assertEquals(0, retirements)
        assertEquals(0, rules)
    }

    @Test fun `a throwing retirement skips the rules pass`() {
        var rules = 0
        val failure = runCatching {
            phoneRulesPhase(
                hasEntries = { true },
                roster = { RevokedRoster.Checked(listOf("writer")) },
                retire = { throw IllegalStateException("retirement") },
                rules = { rules++; true },
            )
        }.exceptionOrNull()

        assertTrue(failure is IllegalStateException)
        assertEquals(0, rules)
    }

    @Test fun `the phase and dispatch share one roster read in a pass with entries and pending commands`() {
        var reads = 0
        val roster = PassRevokedRoster { reads++; RevokedRoster.Checked(listOf("writer")) }
        val retired = mutableListOf<String>()
        phoneRulesPhase(
            hasEntries = { true },
            roster = roster::get,
            retire = { retired += it },
            rules = { false },
        )
        retireRevokedForDispatch(roster, listed = true, client = noFenceClient(), nowMs = 1L) { retired += it }

        assertEquals(1, reads)
        assertEquals(listOf("writer", "writer"), retired)
    }

    @Test fun `dispatch with an unreadable roster retires nothing and proceeds`() {
        val roster = PassRevokedRoster { RevokedRoster.Unavailable }
        var retirements = 0
        retireRevokedForDispatch(roster, listed = true, client = noFenceClient(), nowMs = 1L) { retirements++ }

        assertEquals(0, retirements)
    }

    @Test fun `dispatch with nothing listed and no held command reads no roster`() {
        var reads = 0
        val roster = PassRevokedRoster { reads++; RevokedRoster.Checked(listOf("writer")) }
        retireRevokedForDispatch(roster, listed = false, client = noFenceClient(), nowMs = 1L) { error("unused") }

        assertEquals(0, reads)
    }

    private fun noFenceClient(): NativeClientInterface =
        java.lang.reflect.Proxy.newProxyInstance(
            NativeClientInterface::class.java.classLoader,
            arrayOf(NativeClientInterface::class.java),
        ) { _, method, _ ->
            check(method.name == "phoneRulesFenceAny") { "unexpected ${method.name}" }
            false
        } as NativeClientInterface

    private fun notice(pluginId: String) = NativePhoneRulesNotice(pluginId, "writer", canHold = true, canRefuse = false)

    private fun report(more: Boolean, progressed: Boolean) =
        NativePhoneRulesReport(0u, 0u, 0u, 0u, 0u, more = more, progressed = progressed)
}
