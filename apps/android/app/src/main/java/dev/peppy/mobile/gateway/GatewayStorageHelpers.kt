package dev.peppy.mobile.gateway

import android.content.Context
import android.content.SharedPreferences
import dev.peppy.mobile.enrollment.HostedProvisioningStorage
import dev.peppy.mobile.security.DeviceCredential
import dev.peppy.mobile.security.SecretBox
import dev.peppy.mobile.security.VaultMaterial
import dev.peppy.mobile.security.VaultSecretStore
import dev.peppy.mobile.security.strictUInt
import java.io.File
import java.security.MessageDigest
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient

/** Persisted names in the gateway's secure preferences. Their values are on-disk contracts and never change. */
private const val PREFS = "peppy-secure"
internal const val P_IDENTITY = "identity.v1"
internal const val P_DB_KEY = "db-key.v1"
internal const val P_TOKEN = "token.v1"
internal const val P_PROFILE = "profile.v1"
internal const val P_HEADER = "header.v1"
internal const val P_ANCHOR_FLOOR = "epoch-anchor-floor.v1"
internal const val P_ANCHOR_FINGERPRINT = "epoch-anchor-fingerprint.v1"
internal const val P_KEY_CACHE = "key-cache.v1"
/** Set after the first successful open; a missing database file afterwards is never recreated. */
internal const val P_DB_INITIALIZED = "db-initialized.v1"
internal const val DATABASE_NAME = "peppy.sqlcipher"
internal const val DATABASE_KEY_BYTES = 32
internal const val MAX_VAULT_RESPONSE_BYTES = 256 * 1024

internal data class Identity(val origin: String, val vaultId: String, val deviceId: String) {
    fun encode() = "$origin\n$vaultId\n$deviceId"
}

internal data class HostedRecoveryIdentity(
    val identity: Identity,
    val profile: String,
    val header: String,
    val generation: Long,
)

/**
 * Stateless storage, file and credential helpers used by [NativeGateway]. None of these touch the
 * owner lock or mutable owner state; every caller keeps its own synchronization and fencing.
 */
internal object GatewayStorageHelpers {
    fun databaseFile(context: Context): File = File(context.noBackupFilesDir, DATABASE_NAME)

    fun prefs(context: Context): SharedPreferences = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun identity(prefs: SharedPreferences): Identity? =
        prefs.getString(P_IDENTITY, null)?.split('\n')?.takeIf { it.size == 3 }?.let { Identity(it[0], it[1], it[2]) }

    fun openString(secretBox: SecretBox, prefs: SharedPreferences, purpose: String): String? =
        prefs.getString(purpose, null)?.let { secretBox.open(purpose, it) }?.toString(Charsets.UTF_8)

    fun importCachedKeys(secretBox: SecretBox, prefs: SharedPreferences, opened: NativeClient): Boolean {
        val cache = prefs.getString(P_KEY_CACHE, null)?.let { secretBox.open(P_KEY_CACHE, it) } ?: return false
        return try {
            opened.importNativeKeyCacheFromNativeStorage(cache)
            true
        } catch (_: MobileBindingsException) {
            false
        } finally {
            cache.fill(0)
        }
    }

    fun hasDatabaseFiles(context: Context): Boolean {
        return databaseFiles(context).any { it.exists() }
    }

    fun databaseFiles(context: Context): List<File> {
        val db = databaseFile(context)
        return listOf("", "-wal", "-shm", "-journal").map { File(db.path + it) }
    }

    fun archiveId(identity: Identity): String = MessageDigest.getInstance("SHA-256")
        .digest(identity.encode().toByteArray(Charsets.UTF_8)).joinToString("") { "%02x".format(it) }

    /** Absent pairs are legacy v1; partial, mistyped or malformed metadata must never unpin. */
    fun persistedAnchor(prefs: SharedPreferences): Pair<UInt, String>? {
        val values = prefs.all
        if (!values.containsKey(P_ANCHOR_FLOOR) && !values.containsKey(P_ANCHOR_FINGERPRINT)) return null
        val rawFloor = values[P_ANCHOR_FLOOR] as? String
        val floor = rawFloor?.takeIf { it.isNotEmpty() && it.all { c -> c in '0'..'9' } }?.toUIntOrNull()
        val fingerprint = values[P_ANCHOR_FINGERPRINT] as? String
        check(floor != null && floor > 0u && fingerprint != null &&
            fingerprint.length == 64 && fingerprint.all { it in '0'..'9' || it in 'a'..'f' })
        return floor to fingerprint
    }

    fun isBelowAnchorFloor(credential: DeviceCredential, material: VaultMaterial): Boolean {
        val anchor = credential.anchor ?: return false
        val epoch = try {
            JSONObject(material.profileJson).strictUInt("key_epoch")
        } catch (_: JSONException) {
            return true
        }
        return epoch == null || epoch < anchor.epochFloor
    }

    /** Called only after the core verified this exact phrase and the identity generation fence held. */
    fun rememberVerifiedSecret(context: Context, identity: Identity, passphrase: String) {
        val secret = passphrase.toCharArray()
        try {
            HostedProvisioningStorage.withStorageLock {
                val secrets = VaultSecretStore(HostedProvisioningStorage.store(context))
                if (secrets.saveAndReadbackIfMissing(identity.vaultId, identity.deviceId, secret)) {
                    secrets.removeOriginPendingIfMatching(identity.origin, secret)
                }
            }
        } catch (_: Exception) {
            // Unlock remains valid. Protected recovery material is retained for a later repair.
        } finally {
            secret.fill('\u0000')
        }
    }
}
