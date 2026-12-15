package dev.peppy.mobile.diagnostics

import dev.peppy.mobile.security.AesGcmSecretBox
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.File
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsGrantStoreTest {
    @get:Rule val temporaryFolder = TemporaryFolder()

    private val key: SecretKey = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
    private val secretBox = AesGcmSecretBox { key }
    private val streamId = "3f2504e0-4f89-41d3-9a0c-0305e82c3301"
    private val grant = DiagnosticsStoredGrant(
        grantToken = "grant-token-secret",
        expiresAtMs = 1_900_000_000_000L,
        streamId = streamId,
        ingestUrl = "https://ingest.example.com/base",
    )

    private fun newStore(directory: File = File(temporaryFolder.root, "diagnostics-grant")) =
        DiagnosticsGrantStore(directory, secretBox)

    @Test fun zeroFootprintWhenNoGrantIsWritten() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)

        assertNull(store.read())
        assertFalse(directory.exists())
    }

    @Test fun sealedRoundTripDoesNotStoreTokenInPlaintext() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)

        store.write(grant)
        val read = store.read()

        assertNotNull(read)
        assertEquals(grant.grantToken, read!!.grantToken)
        assertEquals(grant.expiresAtMs, read.expiresAtMs)
        assertEquals(grant.streamId, read.streamId)
        assertEquals(grant.ingestUrl, read.ingestUrl)
        val sealedText = File(directory, "grant.sealed").readText()
        assertFalse(sealedText.contains(grant.grantToken))
        assertFalse(File(directory, "grant.tmp").exists())
    }

    @Test fun toStringRedactsGrantToken() {
        assertEquals("DiagnosticsStoredGrant(redacted)", grant.toString())
        assertFalse(grant.toString().contains(grant.grantToken))
    }

    @Test fun corruptCiphertextIsDeletedAndReadsAsNull() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)
        store.write(grant)
        File(directory, "grant.sealed").writeText("AAAA")

        assertNull(store.read())
        assertFalse(File(directory, "grant.sealed").exists())
    }

    @Test fun wrongPurposeCiphertextIsDeletedAndReadsAsNull() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)
        val payload = """{"grant_token":"t","expires_at_ms":1,"stream_id":"$streamId","ingest_url":"https://a.example.com"}"""
        directory.mkdirs()
        File(directory, "grant.sealed").writeText(secretBox.seal("other-purpose", payload.toByteArray()))

        assertNull(store.read())
        assertFalse(File(directory, "grant.sealed").exists())
    }

    @Test fun invalidPayloadIsDeletedAndReadsAsNull() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)
        val payload = """{"grant_token":"","expires_at_ms":1,"stream_id":"$streamId","ingest_url":"https://a.example.com"}"""
        directory.mkdirs()
        File(directory, "grant.sealed").writeText(
            secretBox.seal(DiagnosticsGrantStore.PURPOSE, payload.toByteArray()),
        )

        assertNull(store.read())
        assertFalse(File(directory, "grant.sealed").exists())
    }

    @Test fun clearRemovesDirectory() {
        val directory = File(temporaryFolder.root, "diagnostics-grant")
        val store = newStore(directory)
        store.write(grant)

        assertTrue(store.clear())

        assertFalse(directory.exists())
        assertNull(store.read())
        assertTrue(store.clear())
    }

    @Test fun acceptsDnsAndIpv4HttpsEndpoints() {
        assertEquals(
            ValidatedIngestEndpoint("https://ingest.example.com", "ingest.example.com"),
            parseDiagnosticsIngestUrl("https://Ingest.Example.com/"),
        )
        assertEquals(
            ValidatedIngestEndpoint("https://ingest.example.com:8443/base", "ingest.example.com:8443"),
            parseDiagnosticsIngestUrl("https://ingest.example.com:8443/base/"),
        )
        assertEquals(
            ValidatedIngestEndpoint("https://ingest.example.com", "ingest.example.com"),
            parseDiagnosticsIngestUrl("https://ingest.example.com:443"),
        )
        assertEquals(
            ValidatedIngestEndpoint("https://192.0.2.10:9000", "192.0.2.10:9000"),
            parseDiagnosticsIngestUrl("https://192.0.2.10:9000"),
        )
    }

    @Test fun rejectsUnsafeEndpoints() {
        listOf(
            null,
            "",
            "http://ingest.example.com",
            "https://[2001:db8::1]/",
            "https://user:pass@ingest.example.com",
            "https://ingest.example.com/?q=1",
            "https://ingest.example.com/#frag",
            "https://ingest.example.com;evil.example.com",
            "https://ingest.example.com,evil.example.com",
            "https://ingest.example.com\t/",
            "https://ingest.example.com /",
            "https://-bad.example.com",
            "https://999.1.1.1",
            "https://ingest.example.com:0",
        ).forEach { raw ->
            assertNull("expected rejection for $raw", parseDiagnosticsIngestUrl(raw))
        }
        assertTrue(parseDiagnosticsIngestUrl("https://ingest.example.com") != null)
    }
}
