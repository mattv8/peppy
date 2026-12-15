package dev.peppy.mobile.diagnostics

import android.content.Context
import dev.peppy.mobile.security.KeystoreSecretBox
import dev.peppy.mobile.security.SecretBox
import org.json.JSONException
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.Locale

/** A continuous-upload grant kept only in sealed, no-backup storage. Never print [grantToken]. */
internal class DiagnosticsStoredGrant(
    val grantToken: String,
    val expiresAtMs: Long,
    val streamId: String,
    val ingestUrl: String,
) {
    override fun toString() = "DiagnosticsStoredGrant(redacted)"
}

/**
 * Keystore-sealed grant storage. Writing is the only operation that creates the directory, so an
 * opted-out device keeps zero footprint. Any unreadable or invalid grant is deleted (fail closed).
 */
internal class DiagnosticsGrantStore(
    private val directory: File,
    private val secretBox: SecretBox = KeystoreSecretBox,
) {
    constructor(context: Context, secretBox: SecretBox = KeystoreSecretBox) :
        this(File(context.noBackupFilesDir, "diagnostics-grant"), secretBox)

    @Synchronized
    fun read(): DiagnosticsStoredGrant? {
        val sealedFile = File(directory, SEALED_FILE)
        if (!sealedFile.isFile) return null
        val grant = try {
            secretBox.open(PURPOSE, sealedFile.readText(Charsets.UTF_8).trim())?.let(::parseGrant)
        } catch (_: IOException) {
            null
        }
        if (grant == null) sealedFile.delete()
        return grant
    }

    @Synchronized
    fun write(grant: DiagnosticsStoredGrant) {
        require(grant.grantToken.isNotEmpty()) { "grant token must not be empty" }
        require(parseDiagnosticsIngestUrl(grant.ingestUrl) != null) { "invalid diagnostics ingest URL" }
        directory.mkdirs()
        val payload = JSONObject()
            .put("grant_token", grant.grantToken)
            .put("expires_at_ms", grant.expiresAtMs)
            .put("stream_id", grant.streamId)
            .put("ingest_url", grant.ingestUrl)
            .toString()
            .toByteArray(Charsets.UTF_8)
        val temporary = File(directory, TEMPORARY_FILE)
        temporary.writeText(secretBox.seal(PURPOSE, payload), Charsets.UTF_8)
        Files.move(
            temporary.toPath(),
            File(directory, SEALED_FILE).toPath(),
            StandardCopyOption.REPLACE_EXISTING,
            StandardCopyOption.ATOMIC_MOVE,
        )
    }

    /** Removes the grant and any other diagnostics grant state. */
    @Synchronized
    fun clear(): Boolean = !directory.exists() || (directory.deleteRecursively() && !directory.exists())

    private fun parseGrant(bytes: ByteArray): DiagnosticsStoredGrant? = try {
        val json = JSONObject(String(bytes, Charsets.UTF_8))
        val grantToken = json.getString("grant_token")
        val expiresAtMs = json.getLong("expires_at_ms")
        val streamId = json.getString("stream_id")
        val ingestUrl = json.getString("ingest_url")
        val endpoint = parseDiagnosticsIngestUrl(ingestUrl)
        if (grantToken.isEmpty() || expiresAtMs <= 0 || !UUID_V4.matches(streamId.lowercase(Locale.ROOT)) ||
            endpoint == null
        ) {
            null
        } else {
            DiagnosticsStoredGrant(grantToken, expiresAtMs, streamId, endpoint.baseUrl)
        }
    } catch (_: JSONException) {
        null
    }

    companion object {
        internal const val PURPOSE = "diagnostics-auto-share-grant:v1"
        private const val SEALED_FILE = "grant.sealed"
        private const val TEMPORARY_FILE = "grant.tmp"
        private val UUID_V4 = Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")
    }
}
