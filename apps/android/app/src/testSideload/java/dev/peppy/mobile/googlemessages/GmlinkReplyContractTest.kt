package dev.peppy.mobile.googlemessages

import java.io.File
import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.NativeGroupClassification

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = LinkTestApplication::class)
class GmlinkReplyContractTest {
    @After fun tearDown() { LinkRuntime.resetForTest() }

    private fun fixture(name: String): JSONObject {
        val root = generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
            .first { File(it, "packages/contracts/fixtures/gmlink-replies/$name.json").isFile }
        return JSONObject(File(root, "packages/contracts/fixtures/gmlink-replies/$name.json").readText())
    }

    @Test fun `status replies retain link state and health`() {
        val root = generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
            .first { File(it, "packages/contracts/fixtures/gmlink-replies/status.json").isFile }
        val fixture = JSONObject(File(root, "packages/contracts/fixtures/gmlink-replies/status.json").readText())
        val linked = LinkStatus.parse(fixture.getJSONObject("linked").toString())
        assertEquals("linked", linked.state)
        assertEquals(42L, linked.seq)
        assertTrue(linked.running)
        assertTrue(linked.healthy)
        assertTrue(linked.phoneResponding)
        assertEquals(1700000000000L, linked.lastOkMs)
        assertEquals("", linked.stopCode)

        for (state in listOf("unlinked", "pairing", "needs_relink", "signed_out")) {
            val status = LinkStatus.parse(fixture.getJSONObject(state).toString())
            assertEquals(state, status.state)
            assertFalse(status.running)
            assertFalse(status.healthy)
            assertEquals(if (state == "needs_relink") "relink_needed" else if (state == "signed_out") "signed_out" else "", status.stopCode)
        }
    }

    @Test fun `candidate snapshot reaches the reconciler intact`() {
        val snapshot = fixture("candidate-snapshot").getJSONObject("snapshot").toString()
        var ingested = ""
        val port = object : RcsGroupIngestPort {
            override fun ingest(snapshotJson: String, nowMs: Long): NativeGroupClassification {
                ingested = snapshotJson
                return NativeGroupClassification(0uL, 0uL, 0uL, 0uL, 0uL, 0uL, 0uL, 0uL, 0uL)
            }
        }
        val reconciler = RcsGroupReconciler(port, object : RcsBootstrapClock { override fun nowMs() = 1L })
        assertEquals("1:2:5", reconciler.reconcileToken(snapshot))
        assertEquals(snapshot, ingested)
    }

    @Test fun `native and upload fixtures are decoded by their adapters`() {
        val native = fixture("native-send-success")
        val refusals = fixture("native-send")
        val media = fixture("media")
        val handle = FixtureHandle()
        LinkRuntime.resetForTest()
        LinkTestDeps.storeFactory = { object : LinkStateStorage {
            override fun read() = ByteArray(0)
            override fun write(state: ByteArray) = Unit
            override fun wipe() = Unit
        } }
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, host: LinkHost): LinkHandle = handle
        }
        val lease = requireNotNull(LinkRuntime.handleLease(ApplicationProvider.getApplicationContext<Context>()))
        val adapter = RcsNativeGoAdapter(lease)
        val command = RcsNativeCommand("command", "conversation", "recipient")
        val route = RcsNativeRouteEvidence("route", 1, "+12025550101", RcsNativeOwnNumberSource.SubscriptionManagerPhoneNumber, "US", 1)
        handle.prepare = native.getJSONObject("prepared").toString()
        val prepared = adapter.prepare(command, 1, route, null)
        assertEquals("1:2:5", JSONObject(prepared.candidateSnapshotJson).getString("snapshot_token"))
        assertEquals(1uL, prepared.runGeneration)
        assertEquals(2uL, prepared.streamEpoch)
        handle.route = native.getJSONObject("route").toString()
        assertEquals(native.getJSONObject("route").getString("observation"), adapter.bindRoute(prepared.ticketId, RcsNativeContextTuple(1uL, 1uL, 1uL), 1uL, 1L))
        handle.prepare = native.getJSONObject("prepare_invalid").toString()
        assertThrows(IllegalStateException::class.java) { adapter.prepare(command, 1, route, null) }
        handle.route = native.getJSONObject("route_rejected").toString()
        assertThrows(IllegalStateException::class.java) { adapter.bindRoute(prepared.ticketId, RcsNativeContextTuple(1uL, 1uL, 1uL), 1uL, 1L) }
        handle.commit = refusals.getJSONObject("commit_rejected").toString()
        handle.revoke = refusals.getJSONObject("revoke_none").toString()
        assertEquals(RcsNativeCommitResult.Rejected, adapter.commit(prepared.ticketId, "{}"))
        assertEquals(RcsNativeRevokeResult.None, adapter.revoke(prepared.ticketId))
        val upload = RcsMediaSendGoAdapter(lease)
        val attachment = RcsMediaAttachment("command", "conversation", "recipient", 0u, "attachment", "image/jpeg", "source.jpg", 5uL)
        handle.upload = media.getJSONObject("upload_ok").toString()
        val result = upload.upload(File("source.jpg"), attachment)
        assertEquals("ok", result.code)
        assertEquals(media.getJSONObject("upload_ok").getString("media_ref"), result.mediaRef)
        handle.upload = media.getJSONObject("upload_invalid").toString()
        val invalid = upload.upload(File("source.jpg"), attachment)
        assertEquals("invalid_request", invalid.code)
        assertNull(invalid.mediaRef)
    }

    private class FixtureHandle : LinkHandle {
        var prepare = ""
        var route = ""
        var commit = ""
        var revoke = ""
        var upload = ""
        override fun pair(cookiesJson: ByteArray) = Unit
        override fun relink() = Unit
        override fun run() = Unit
        override fun checkHealth() = 0L
        override fun unlink() = Unit
        override fun stop() = Unit
        override fun close() = Unit
        override fun status() = ""
        override fun prepareNativeRcs(requestJson: String) = prepare
        override fun bindNativeRcsRoute(ticketId: String, linkGeneration: Long, sessionGeneration: Long, contextRevision: Long, mappingRevision: Long, observedAtMs: Long) = route
        override fun commitNativeRcs(ticketId: String, commitJson: String) = commit
        override fun revokeNativeSend(ticketId: String) = revoke
        override fun uploadRcsMedia(requestJson: String) = upload
    }
}
