package dev.peppy.mobile.gateway

import android.content.Context
import android.content.SharedPreferences
import androidx.annotation.VisibleForTesting
import dev.peppy.mobile.RelayWakeRuntime
import dev.peppy.mobile.RemoteMessagingService
import dev.peppy.mobile.account.HostedAccountClient
import dev.peppy.mobile.contacts.ContactSyncHost
import dev.peppy.mobile.contacts.ContactSyncPreferences
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.enrollment.HostedProvisioningStorage
import dev.peppy.mobile.security.CredentialParser
import dev.peppy.mobile.security.DeviceCredential
import dev.peppy.mobile.security.KeystoreSecretBox
import dev.peppy.mobile.security.SecretBox
import dev.peppy.mobile.security.VaultMaterial
import dev.peppy.mobile.security.VaultSecretStore
import dev.peppy.mobile.security.strictUInt
import java.io.File
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import java.util.concurrent.CopyOnWriteArraySet
import org.json.JSONException
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeAttachmentRetentionProtocolHeader
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NativeEnrollmentClientKind
import uniffi.peppy_mobile_bindings.NativeEnrollmentIdentity
import uniffi.peppy_mobile_bindings.NativeOpenConfig
import uniffi.peppy_mobile_bindings.attachmentRetentionProtocolHeader
import uniffi.peppy_mobile_bindings.newNativeExistingOwnerEnrollmentClient
import uniffi.peppy_mobile_bindings.openNativeClient
import uniffi.peppy_mobile_bindings.restoreHostedProvisioningForIdentity

enum class ImportResult {
    /** First enrollment: a new SQLCipher key was generated for this vault device. */
    IMPORTED,
    /** Same origin/vault/device re-imported: token and vault material refreshed, DB key kept. */
    UPDATED,
    INVALID_CREDENTIAL,
    SERVER_REJECTED,
    SETUP_TOKEN_REJECTED,
    SETUP_WINDOW_CLOSED,
    INSTANCE_ALREADY_CLAIMED,
    NOT_A_GATEWAY,
    NETWORK_ERROR,
    /** A different origin/vault/device is already bound to this install's database. */
    IDENTITY_MISMATCH,
    /** Local data exists without its wrapped key; a new key would orphan it, so import refuses. */
    EXISTING_DATA_WITHOUT_KEY,
    STORAGE_ERROR,
}

enum class UnlockResult {
    UNLOCKED,
    NOT_ENROLLED,
    DATABASE_UNAVAILABLE,
    WRONG_PASSPHRASE,
    /** A credential re-import replaced the binding while unlocking; nothing was cached. */
    SUPERSEDED,
    FAILED,
}

/** `databaseOpen` (SQLCipher key accepted) is deliberately distinct from shared-vault key readiness. */
data class GatewayStatus(
    val enrolled: Boolean,
    val origin: String?,
    val databaseOpen: Boolean,
    val sharedKeysReady: Boolean,
    val syncPhase: SyncPhase = SyncPhase.BOOTSTRAP,
    val recoveryReason: RecoveryReason? = null,
    val outboxRejection: String? = null,
    val softRejection: SoftRejection? = null,
    val setupProgress: SetupProgress? = null,
    val historyTooLarge: Boolean = false,
    /** True when the marker came from a page-append byte cap (7 day recheck); the card copy names the matching interval. */
    val historyTooLargeByteCap: Boolean = false,
)

sealed interface SetupProgress {
    data object Checking : SetupProgress
    data class Downloading(val staged: Long, val expected: Long) : SetupProgress
    data class Organizing(val remaining: Long) : SetupProgress
}

/** Only produced when the database is open and the shared vault purpose keys are installed. */
class GatewaySession(
    val client: NativeClient,
    val origin: String,
    val deviceId: String,
    internal val bearerToken: String,
    internal val generation: Long,
    internal val vaultId: String = "",
) {
    internal fun reachabilityBinding() = GatewayReachabilityBinding(origin, vaultId, deviceId, bearerToken, generation)
}
/** Credential-only binding used for authenticated reachability checks while vault keys are locked. */
internal class GatewayReachabilityBinding(
    val origin: String,
    val vaultId: String,
    val deviceId: String,
    val bearerToken: String,
    val generation: Long,
) {
    override fun toString() = "GatewayReachabilityBinding(redacted)"
}
/** Token-free identity safe to retain in UI state across suspension. */
internal data class GatewayAccountIdentity(
    val origin: String,
    val vaultId: String,
    val deviceId: String,
    val generation: Long,
)

/** Bearer credentials must not gain a generated `toString`, `copy`, or component API. */
internal class GatewayAccountCredential(val origin: String, val vaultId: String, val deviceId: String, val bearerToken: String, val generation: Long) {
    override fun toString() = "GatewayAccountCredential(redacted)"
}
internal class OwnerEnrollmentMaterial(
    val origin: String,
    val vaultId: String,
    val deviceId: String,
    val profileJson: String,
    val headerJson: String,
    val retentionProtocolHeader: NativeAttachmentRetentionProtocolHeader?,
)

/**
 * The one process-wide owner of the generated [NativeClient]. Rust remains the sole owner of
 * message, outbox, journal and carrier-attempt state; this object only holds the binding identity
 * and Keystore-wrapped secrets:
 *  - the SQLCipher database key, generated exactly once per install binding and never replaced;
 *  - the device bearer token and the public vault profile/check header;
 *  - the opaque C3 purpose-key cache, so receivers and workers never run Argon2.
 */
object NativeGateway {
    private const val PREFS = "peppy-secure"
    private const val P_IDENTITY = "identity.v1"
    private const val P_DB_KEY = "db-key.v1"
    private const val P_TOKEN = "token.v1"
    private const val P_PROFILE = "profile.v1"
    private const val P_HEADER = "header.v1"
    private const val P_ANCHOR_FLOOR = "epoch-anchor-floor.v1"
    private const val P_ANCHOR_FINGERPRINT = "epoch-anchor-fingerprint.v1"
    private const val P_KEY_CACHE = "key-cache.v1"
    /** Set after the first successful open; a missing database file afterwards is never recreated. */
    private const val P_DB_INITIALIZED = "db-initialized.v1"
    private const val DATABASE_NAME = "peppy.sqlcipher"
    private const val DATABASE_KEY_BYTES = 32
    private const val MAX_VAULT_RESPONSE_BYTES = 256 * 1024

    @VisibleForTesting
    @Volatile
    internal var secretBox: SecretBox = KeystoreSecretBox

    @Suppress("PLATFORM_CLASS_MAPPED_TO_KOTLIN")
    private val lock: java.lang.Object = java.lang.Object()
    /** Serializes passphrase unlocks; never held while the owner [lock] is needed by receivers. */
    private val unlockLock = Any()
    private var client: NativeClient? = null
    private var sharedKeysReady = false
    /** Incremented whenever the open client or its vault material is replaced. */
    private var generation = 0L
    private var producerReadyGeneration = -1L
    private var nextLeaseId = 0L
    private val sendRevokers = mutableMapOf<Long, MutableMap<Long, () -> Unit>>()
    /** Lock-free so listeners can register from main-thread lifecycle callbacks while the owner lock is held. */
    private val retirementListeners = CopyOnWriteArraySet<() -> Unit>()
    private var retirement: Retirement? = null
    @VisibleForTesting internal var relayArchiveHook: (() -> Unit)? = null

    private enum class RetirementState { REVOKING, REVOCATION_FAILED, COMMIT_FAILED }

    private data class Retirement(
        val generation: Long,
        val client: NativeClient?,
        val revokers: List<() -> Unit>,
        val durableCommitRequired: Boolean = false,
        var state: RetirementState = RetirementState.REVOKING,
    )

    private data class Identity(val origin: String, val vaultId: String, val deviceId: String) {
        fun encode() = "$origin\n$vaultId\n$deviceId"
    }

    private data class HostedRecoveryIdentity(
        val identity: Identity,
        val profile: String,
        val header: String,
        val generation: Long,
    )

    /** Captures this exact open owner and arms the ticket revoker in the same lock section. */
    internal fun acquireRcsSendLease(context: Context, ticketId: String, revoke: () -> Unit): RcsGatewayLease? = synchronized(lock) {
        if (ticketId.isEmpty() || retirement != null) return null
        val opened = client ?: return null
        identity(prefs(context)) ?: return null
        val leaseId = ++nextLeaseId
        val capturedGeneration = generation
        sendRevokers.getOrPut(capturedGeneration) { mutableMapOf() }[leaseId] = revoke
        RcsGatewayLease(opened, capturedGeneration) {
            synchronized(lock) { sendRevokers[capturedGeneration]?.remove(leaseId) }
        }
    }

    private fun waitForRetirement(): Boolean = synchronized(lock) {
        while (retirement?.state == RetirementState.REVOKING) {
            try {
                lock.wait()
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                return false
            }
        }
        true
    }

    private fun reserveRetirement(): Retirement? = synchronized(lock) {
        retirement?.let { pending ->
            if (pending.state == RetirementState.REVOKING) return null
            pending.state = RetirementState.REVOKING
            return pending
        }
        Retirement(generation, client, sendRevokers.remove(generation)?.values?.toList().orEmpty()).also {
            retirement = it
            retirementListeners.forEach { listener -> runCatching(listener) }
        }
    }

    /** Retires ephemeral host authority before this gateway session is replaced or torn down. */
    internal fun addRetirementListener(listener: () -> Unit): () -> Unit {
        retirementListeners += listener
        return { retirementListeners -= listener }
    }

    /** Calls Go-only revokers without the owner lock; every registered ticket gets a chance. */
    private fun revoke(retirement: Retirement): Boolean {
        var succeeded = true
        retirement.revokers.forEach {
            try {
                it()
            } catch (_: Exception) {
                succeeded = false
            }
        }
        return succeeded
    }

    private fun failRetirement(token: Retirement) = synchronized(lock) {
        check(retirement === token)
        check(generation == token.generation && client === token.client)
        token.state = RetirementState.REVOCATION_FAILED
        lock.notifyAll()
    }

    private fun finishRetirement(token: Retirement) = synchronized(lock) {
        check(retirement === token)
        check(generation == token.generation && client === token.client)
        client?.dispose()
        client = null
        sharedKeysReady = false
        generation++
        retirement = null
        lock.notifyAll()
    }

    fun databaseFile(context: Context) = File(context.noBackupFilesDir, DATABASE_NAME)

    /** Opens (once) the SQLCipher database. Does not imply the shared vault keys are available. */
    fun open(context: Context): NativeClient? {
        if (!SyncDiagnostics.enabled) return openUnchecked(context)
        val cold = synchronized(lock) { client == null }
        return SyncDiagnostics.measureNativeOpen(cold, succeeded = { it != null }) { openUnchecked(context) }
    }

    private fun openUnchecked(context: Context, retirementToken: Retirement? = null): NativeClient? = synchronized(lock) {
        if (retirement !== retirementToken) return null
        client?.let { return it }
        val prefs = prefs(context)
        val identity = identity(prefs) ?: return null
        val anchor = try {
            persistedAnchor(prefs)
        } catch (_: IllegalStateException) {
            return null
        }
        // SQLCipher would silently create an empty database at a missing path. That is only
        // legitimate for the very first open of a fresh enrollment (no initialized marker, still in
        // BOOTSTRAP). Otherwise the file was lost: record recovery and never create a new one.
        val state = GatewayStateStore(context)
        if (!databaseFile(context).exists() &&
            (prefs.getBoolean(P_DB_INITIALIZED, false) || state.phase != SyncPhase.BOOTSTRAP)
        ) {
            try {
                if (state.phase != SyncPhase.RECOVERY_REQUIRED) state.requireRecovery(RecoveryReason.DATABASE_MISSING)
            } catch (_: IllegalStateException) {
                // Not persisted this time; the open is still refused and retried on next access.
            }
            return null
        }
        val key = prefs.getString(P_DB_KEY, null)?.let { secretBox.open(P_DB_KEY, it) } ?: return null
        val opened = try {
            if (key.size != DATABASE_KEY_BYTES) return null
            openNativeClient(NativeOpenConfig(databaseFile(context).absolutePath, identity.vaultId, identity.deviceId, key))
        } catch (_: MobileBindingsException) {
            return null
        } finally {
            key.fill(0)
        }
        if (!prefs.getBoolean(P_DB_INITIALIZED, false) && !prefs.edit().putBoolean(P_DB_INITIALIZED, true).commit()) {
            opened.dispose()
            return null
        }
        try {
            anchor?.let { opened.setEpochAnchor(it.first, it.second) }
            sharedKeysReady = importCachedKeys(prefs, opened)
        } catch (_: Exception) {
            opened.dispose()
            sharedKeysReady = false
            return null
        }
        client = opened
        opened
    }

    fun status(context: Context): GatewayStatus {
        val opened = open(context) != null
        val state = GatewayStateStore(context)
        return synchronized(lock) {
            val identity = identity(prefs(context))
            val setupProgress = state.setupProgress?.let {
                when (it.phase) {
                    GatewayStateStore.SetupPhase.CHECKING -> SetupProgress.Checking
                    GatewayStateStore.SetupPhase.DOWNLOADING -> SetupProgress.Downloading(it.staged, it.expected)
                    GatewayStateStore.SetupPhase.ORGANIZING -> SetupProgress.Organizing(it.remaining)
                }
            }
            GatewayStatus(
                identity != null, identity?.origin, opened, opened && sharedKeysReady,
                state.phase, state.recoveryReason, state.outboxRejection, state.softRejection,
                setupProgress, state.hasHistoryTooLarge,
                state.historyTooLargeKind == HistoryTooLargeKind.DOWNLOAD_BYTE_CAP,
            )
        }
    }

    /** A ready session for background sync, or null while not enrolled, unopenable, or locked. */
    fun session(context: Context): GatewaySession? {
        val opened = open(context) ?: return null
        return synchronized(lock) {
            if (!sharedKeysReady) return null
            val prefs = prefs(context)
            val identity = identity(prefs) ?: return null
            val token = prefs.getString(P_TOKEN, null)?.let { secretBox.open(P_TOKEN, it) } ?: return null
            try {
                GatewaySession(opened, identity.origin, identity.deviceId, String(token, Charsets.UTF_8), generation, identity.vaultId)
            } finally {
                token.fill(0)
            }
        }
    }

    /** Opens producer access only after this exact client generation completed retention negotiation. */
    internal fun markProducerReady(context: Context, session: GatewaySession): Boolean = synchronized(lock) {
        if (!isCurrent(context, session)) return false
        producerReadyGeneration = session.generation
        true
    }

    /** Capture workers defer without touching the core until their open generation is negotiated. */
    internal fun producerClient(context: Context): NativeClient? = synchronized(lock) {
        val opened = open(context) ?: return null
        if (producerReadyGeneration == generation) opened else null
    }

    /** Prevents a response authenticated for a replaced vault/device binding from mutating its successor. */
    internal fun isCurrent(context: Context, session: GatewaySession): Boolean = synchronized(lock) {
        client === session.client && generation == session.generation && identity(prefs(context))?.let {
            it.origin == session.origin && it.deviceId == session.deviceId
        } == true
    }

    /** Only short preference commits belong here; never perform transport or core work under this lock. */
    internal fun commitForSession(context: Context, session: GatewaySession, commit: () -> Unit): Boolean = synchronized(lock) {
        if (retirement != null || !isCurrent(context, session)) return@synchronized false
        commit()
        true
    }

    /**
     * Returns the active enrolled binding without opening or exposing vault keys. The generation
     * fences asynchronous probe and worker results from a replaced binding.
     */
    internal fun reachabilityBinding(context: Context): GatewayReachabilityBinding? = synchronized(lock) {
        val prefs = prefs(context)
        val identity = identity(prefs) ?: return null
        val token = prefs.getString(P_TOKEN, null)?.let { secretBox.open(P_TOKEN, it) } ?: return null
        try {
            GatewayReachabilityBinding(identity.origin, identity.vaultId, identity.deviceId, String(token, Charsets.UTF_8), generation)
        } finally {
            token.fill(0)
        }
    }

    /** Captures only non-secret binding identity for UI request scopes. */
    internal fun accountIdentity(context: Context): GatewayAccountIdentity? = synchronized(lock) {
        val prefs = prefs(context)
        val identity = identity(prefs) ?: return null
        val token = prefs.getString(P_TOKEN, null)?.let { secretBox.open(P_TOKEN, it) } ?: return null
        token.fill(0)
        GatewayAccountIdentity(identity.origin, identity.vaultId, identity.deviceId, generation)
    }

    /** Account HTTP may run while keys are locked; it never opens or exports vault key material. */
    internal fun accountCredential(context: Context): GatewayAccountCredential? = synchronized(lock) {
        val prefs = prefs(context); val identity = identity(prefs) ?: return null
        val token = prefs.getString(P_TOKEN, null)?.let { secretBox.open(P_TOKEN, it) } ?: return null
        try { GatewayAccountCredential(identity.origin, identity.vaultId, identity.deviceId, String(token, Charsets.UTF_8), generation) }
        finally { token.fill(0) }
    }

    internal fun isCurrentAccountIdentity(context: Context, captured: GatewayAccountIdentity): Boolean = synchronized(lock) {
        generation == captured.generation && identity(prefs(context))?.let {
            it.origin == captured.origin && it.vaultId == captured.vaultId && it.deviceId == captured.deviceId
        } == true
    }

    /** Selects a freshly decrypted credential only after the token-free identity fence succeeds. */
    internal fun currentAccountCredential(
        context: Context,
        captured: GatewayAccountIdentity,
    ): GatewayAccountCredential? = synchronized(lock) {
        if (!isCurrentAccountIdentity(context, captured)) return null
        accountCredential(context)
    }

    /**
     * Re-selects the current bearer only when [captured] still identifies the active binding.
     * Call immediately before authenticated account HTTP; a null result means the captured UI scope
     * was invalidated and no credential from it may be reused.
     */
    internal fun currentAccountCredential(
        context: Context,
        captured: GatewayAccountCredential,
    ): GatewayAccountCredential? = synchronized(lock) {
        if (!isCurrentAccountCredential(context, captured)) return null
        accountCredential(context)
    }

    /** Builds a fresh current account transport from a token-free captured identity. */
    internal fun currentAccountHttp(
        context: Context,
        captured: GatewayAccountIdentity,
    ): GatewayHttp? = synchronized(lock) {
        val credential = currentAccountCredential(context, captured) ?: return null
        val opened = open(context) ?: return null
        GatewayHttp(credential.origin, credential.bearerToken).also {
            it.initializeRetentionProtocol(opened.attachmentRetentionProtocolEnabled())
        }
    }

    /** Builds a fresh current account transport initialized from the core's negotiated protocol state. */
    internal fun currentAccountHttp(
        context: Context,
        captured: GatewayAccountCredential,
    ): GatewayHttp? = synchronized(lock) {
        val credential = currentAccountCredential(context, captured) ?: return null
        val opened = open(context) ?: return null
        GatewayHttp(credential.origin, credential.bearerToken).also {
            it.initializeRetentionProtocol(opened.attachmentRetentionProtocolEnabled())
        }
    }

    /** Fences account-only requests without opening a client or taking the core mutex on the UI thread. */
    internal fun isCurrentAccountCredential(context: Context, credential: GatewayAccountCredential): Boolean = synchronized(lock) {
        generation == credential.generation && identity(prefs(context))?.let {
            it.origin == credential.origin && it.vaultId == credential.vaultId && it.deviceId == credential.deviceId
        } == true
    }

    /** Applies a captured enrollment's volatile relay state only while that exact binding remains live. */
    internal fun applyCurrentRelayRuntime(
        context: Context,
        credential: GatewayAccountCredential,
        apply: () -> Unit,
    ): Boolean = synchronized(lock) {
        if (retirement != null || !isCurrentAccountCredential(context, credential)) return@synchronized false
        apply()
        true
    }

    internal fun ownerEnrollmentMaterial(context: Context): OwnerEnrollmentMaterial? = synchronized(lock) {
        if (!sharedKeysReady) return null
        val prefs = prefs(context)
        val identity = identity(prefs) ?: return null
        val profile = openString(prefs, P_PROFILE) ?: return null
        val header = openString(prefs, P_HEADER) ?: return null
        val protocolHeader = if (client?.attachmentRetentionProtocolEnabled() == true) attachmentRetentionProtocolHeader() else null
        OwnerEnrollmentMaterial(identity.origin, identity.vaultId, identity.deviceId, profile, header, protocolHeader)
    }

    /**
     * Archives a revoked enrollment before removing its active binding.  The archive is deliberately
     * private app storage: it prevents a new pairing from ever opening the old device database,
     * while retaining the ciphertext and its Keystore-wrapped key for support/recovery.
     */
    internal fun archiveEnrollment(context: Context): Boolean {
        var token: Retirement? = null
        while (token == null) {
            val reserved = synchronized(lock) {
                val prefs = prefs(context)
                identity(prefs) ?: return false
                if (!ContactSyncPreferences(context).disableForIdentityTeardown()) return false
                reserveRetirement()
            }
            if (reserved != null) {
                token = reserved
                continue
            }
            if (!waitForRetirement()) return false
        }
        val retirementToken = checkNotNull(token)
        if (!revoke(retirementToken)) {
            // Keep the exact owner fenced so a later explicit mutation can retry every revoker.
            failRetirement(retirementToken)
            return false
        }
        var staging: File? = null
        try {
            val prepared = synchronized(lock) {
                if (retirement !== retirementToken || generation != retirementToken.generation || client !== retirementToken.client) return@synchronized false
                val prefs = prefs(context)
                val identity = identity(prefs) ?: return@synchronized false
                val archive = File(context.noBackupFilesDir, "peppy-archives/${archiveId(identity)}")
                staging = File(archive.parentFile, ".${archive.name}.staging")
            // Quiesce the client before inspecting SQLite's database/WAL pair.  Copying while a
            // worker can append a WAL frame could make an archive that is internally inconsistent.
            client?.dispose(); client = null; sharedKeysReady = false; generation++
            if (!archive.exists()) {
                if (checkNotNull(staging).exists()) {
                    // A published archive is authoritative; without one, active files must still
                    // be intact before discarding an interrupted unpublished copy.
                    if (!databaseFile(context).isFile || prefs.getString(P_DB_KEY, null) == null) {
                        staging = null
                        return@synchronized false
                    }
                    if (!checkNotNull(staging).deleteRecursively()) {
                        staging = null
                        return@synchronized false
                    }
                }
                if (!checkNotNull(staging).mkdirs()) return@synchronized false
                // Copy first, then atomically publish the completed archive directory. Active
                // files are only removed after every sidecar and wrapped key have a durable copy.
                databaseFiles(context).forEach { source ->
                    if (source.exists()) source.copyTo(File(checkNotNull(staging), source.name), overwrite = false)
                }
                val wrappedKey = prefs.getString(P_DB_KEY, null) ?: return false
                File(checkNotNull(staging), "db-key.sealed").writeText(wrappedKey, Charsets.UTF_8)
                File(checkNotNull(staging), "identity").writeText(identity.encode(), Charsets.UTF_8)
                if (!checkNotNull(staging).renameTo(archive)) return@synchronized false
            }
            // An archive left by an interrupted cleanup is resumable, but never substitute a
            // different identity/key record for the active enrollment.
                if (archive.resolve("identity").readText(Charsets.UTF_8) != identity.encode() ||
                !archive.resolve("db-key.sealed").isFile
                ) return@synchronized false
            databaseFiles(context).forEach { file -> if (file.exists() && !file.delete()) return false }
                true
            }
            if (!prepared) return false
            // The retirement token and incremented generation fence the captured owner while relay
            // bookkeeping takes its journal lock. Do not hold the native owner monitor here: relay
            // publication revalidates this generation before it can publish.
            relayArchiveHook?.invoke()
            RelayWakeRuntime.archiveEnrollment(context)
            return synchronized(lock) {
                if (retirement !== retirementToken || generation != retirementToken.generation + 1 || client != null) return@synchronized false
                val prefs = prefs(context)
                if (identity(prefs) == null) return@synchronized false
                ContactSyncHost.ensureObserver(context)
                if (!prefs.edit().clear().commit()) return@synchronized false
                GatewayStateStore(context).resetForNewEnrollment()
                ServerReachabilityState.clear()
                RemoteMessagingService.stop(context)
                true
            }
        } catch (_: IOException) {
            return false
        } finally {
                staging?.takeIf(File::exists)?.deleteRecursively()
                synchronized(lock) {
                retirement = null
                lock.notifyAll()
                }
        }
    }

    /** Preflight used before consuming a one-use pairing credential. */
    internal fun canImportIdentity(context: Context, origin: String, vaultId: String, deviceId: String): Boolean = synchronized(lock) {
        val existing = identity(prefs(context))
        val requested = Identity(origin, vaultId, deviceId)
        existing?.let { return it == requested }
        !prefs(context).contains(P_DB_KEY) && !prefs(context).contains(P_KEY_CACHE) && !hasDatabaseFiles(context)
    }

    /** Bounded file bytes → strict parse → authenticated `/v1/vault` binding → persistence. */
    fun importCredential(context: Context, credentialBytes: ByteArray, beforeCommit: () -> Boolean = { true }): ImportResult {
        val credential = CredentialParser.parse(credentialBytes) ?: return ImportResult.INVALID_CREDENTIAL
        val response = try {
            GatewayHttp(credential.origin, credential.deviceToken).get("/v1/vault")
        } catch (_: IOException) {
            return ImportResult.NETWORK_ERROR
        }
        if (!response.ok) {
            return if (response.code == 401 || response.code == 403) ImportResult.SERVER_REJECTED else ImportResult.NETWORK_ERROR
        }
        val body = response.body?.takeIf { it.length <= MAX_VAULT_RESPONSE_BYTES } ?: return ImportResult.SERVER_REJECTED
        val material = when (val verified = verifyVault(credential, body)) {
            is VaultCheck.Verified -> verified.material
            VaultCheck.NotGateway -> return ImportResult.NOT_A_GATEWAY
            VaultCheck.Mismatch -> return ImportResult.SERVER_REJECTED
        }
        return persistVerified(context, credential, material, beforeCommit)
    }

    /** Installs only an identity validated by the opaque Rust enrollment client. */
    internal fun installEnrollmentIdentity(context: Context, identity: NativeEnrollmentIdentity): ImportResult {
        val metadata = identity.metadata()
        val credential = try {
            DeviceCredential(metadata.origin, metadata.vaultId, metadata.deviceId, identity.credentialForNativeSecureStore())
        } catch (_: MobileBindingsException) {
            return ImportResult.SERVER_REJECTED
        }
        val installed = persistVerified(context, credential, VaultMaterial(metadata.profileJson, metadata.headerJson))
        if (installed != ImportResult.IMPORTED && installed != ImportResult.UPDATED) return installed
        val opened = open(context) ?: return ImportResult.STORAGE_ERROR
        return try {
            identity.activateInto(opened)
            val cache = opened.exportNativeKeyCacheForNativeStorage(
                org.json.JSONObject(metadata.profileJson).strictUInt("key_epoch")!!.toInt().toUInt(),
            )
            try {
                if (!prefs(context).edit().putString(P_KEY_CACHE, secretBox.seal(P_KEY_CACHE, cache)).commit()) return ImportResult.STORAGE_ERROR
            } finally { cache.fill(0) }
            synchronized(lock) { sharedKeysReady = true }
            installed
        } catch (_: Exception) {
            ImportResult.SERVER_REJECTED
        }
    }

    /** Installs a shared-secret admission after the Rust-produced header verifies the entered phrase. */
    internal fun installPhraseEnrollmentIdentity(
        context: Context,
        identity: NativeEnrollmentIdentity,
        passphrase: String,
    ): ImportResult {
        val metadata = identity.metadata()
        val credential = try {
            DeviceCredential(metadata.origin, metadata.vaultId, metadata.deviceId, identity.credentialForNativeSecureStore())
        } catch (_: MobileBindingsException) {
            return ImportResult.SERVER_REJECTED
        }
        val installed = persistVerified(context, credential, VaultMaterial(metadata.profileJson, metadata.headerJson))
        if (installed != ImportResult.IMPORTED && installed != ImportResult.UPDATED) return installed
        return when (unlock(context, passphrase)) {
            UnlockResult.UNLOCKED -> installed
            UnlockResult.WRONG_PASSPHRASE -> ImportResult.SERVER_REJECTED
            UnlockResult.NOT_ENROLLED, UnlockResult.DATABASE_UNAVAILABLE, UnlockResult.FAILED, UnlockResult.SUPERSEDED -> ImportResult.STORAGE_ERROR
        }
    }

    internal sealed interface VaultCheck {
        class Verified(val material: VaultMaterial) : VaultCheck
        data object NotGateway : VaultCheck
        data object Mismatch : VaultCheck
    }

    /** The server must confirm the credential's own vault/device identity and gateway role. */
    internal fun verifyVault(credential: DeviceCredential, body: String): VaultCheck = try {
        val vault = JSONObject(body)
        val profile = vault.getJSONObject("public_key_profile")
        val epoch = vault.strictUInt("key_epoch")
        when {
            vault.getString("vault_id") != credential.vaultId ||
                vault.getString("device_id") != credential.deviceId ||
                profile.getString("vault_id") != credential.vaultId -> VaultCheck.Mismatch
            epoch == null || profile.strictUInt("key_epoch") != epoch -> VaultCheck.Mismatch
            vault.getString("role") !in setOf("gateway", "owner") -> VaultCheck.NotGateway
            else -> {
                val header = String(Base64.getMimeDecoder().decode(vault.getString("encrypted_vault_check_header")), Charsets.UTF_8)
                JSONObject(header) // must itself be JSON; Rust parses it strictly at unlock.
                VaultCheck.Verified(VaultMaterial(profile.toString(), header))
            }
        }
    } catch (_: JSONException) {
        VaultCheck.Mismatch
    } catch (_: IllegalArgumentException) {
        VaultCheck.Mismatch
    }

    /**
     * Persists an authenticated credential. The binding (origin, vault, device) is immutable: a
     * different binding is refused, and a re-import of the same binding never touches the
     * database key. A first import refuses if any database file or key record already exists.
     */
    internal fun persistVerified(context: Context, credential: DeviceCredential, material: VaultMaterial, beforeCommit: () -> Boolean = { true }): ImportResult {
        // A profile below the anchor floor is stale: refuse it before anything is persisted.
        if (isBelowAnchorFloor(credential, material)) return ImportResult.SERVER_REJECTED
        return persistVerifiedFenced(context, credential, material, beforeCommit)
    }

    private fun isBelowAnchorFloor(credential: DeviceCredential, material: VaultMaterial): Boolean {
        val anchor = credential.anchor ?: return false
        val epoch = try {
            JSONObject(material.profileJson).strictUInt("key_epoch")
        } catch (_: JSONException) {
            return true
        }
        return epoch == null || epoch < anchor.epochFloor
    }

    private fun persistVerifiedFenced(context: Context, credential: DeviceCredential, material: VaultMaterial, beforeCommit: () -> Boolean): ImportResult {
        while (true) {
            val decision = synchronized(lock) {
                when {
                    retirement != null -> reserveRetirement()?.let { RetirementDecision(token = it) }
                        ?: RetirementDecision(wait = true)
                    wouldChangeGeneration(context, credential, material) ->
                        RetirementDecision(token = checkNotNull(reserveRetirement()))
                    else -> {
                        RetirementDecision(result = persistVerifiedLocked(context, credential, material, beforeCommit, null))
                    }
                }
            }
            decision.result?.let { result ->
                if (result == ImportResult.IMPORTED || result == ImportResult.UPDATED) RelayWakeRuntime.enrollmentChanged(context)
                return result
            }
            if (decision.wait) {
                if (!waitForRetirement()) return ImportResult.STORAGE_ERROR
                continue
            }
            val token = decision.token
            if (token != null && !revoke(token)) {
                failRetirement(token)
                return ImportResult.STORAGE_ERROR
            }
            val result = synchronized(lock) {
                if (token != null && (retirement !== token || generation != token.generation || client !== token.client)) {
                    return@synchronized ImportResult.STORAGE_ERROR
                }
                var result: ImportResult? = null
                try {
                    persistVerifiedLocked(context, credential, material, beforeCommit, token).also { result = it }
                } finally {
                    if (token != null && retirement === token) {
                        if (token.durableCommitRequired && result !in setOf(ImportResult.IMPORTED, ImportResult.UPDATED)) {
                            token.state = RetirementState.COMMIT_FAILED
                        } else {
                            retirement = null
                        }
                        lock.notifyAll()
                    }
                }
            }
            if (result == ImportResult.IMPORTED || result == ImportResult.UPDATED) RelayWakeRuntime.enrollmentChanged(context)
            return result
        }
    }

    /** Runs under [lock] after any required retirement has fenced the captured owner. */
    private fun persistVerifiedLocked(
        context: Context,
        credential: DeviceCredential,
        material: VaultMaterial,
        beforeCommit: () -> Boolean,
        retirementToken: Retirement?,
    ): ImportResult {
        if (!beforeCommit()) return ImportResult.IDENTITY_MISMATCH
        val prefs = prefs(context)
        val requested = Identity(credential.origin, credential.vaultId, credential.deviceId)
        val existing = identity(prefs)
        val storedAnchor = try {
            persistedAnchor(prefs)
        } catch (_: IllegalStateException) {
            return ImportResult.STORAGE_ERROR
        }
        val importedAnchor = credential.anchor?.let { it.epochFloor to it.profileFingerprint }
        if (storedAnchor != null && importedAnchor != null &&
            (importedAnchor.first < storedAnchor.first ||
                (importedAnchor.first == storedAnchor.first && importedAnchor.second != storedAnchor.second))
        ) return ImportResult.SERVER_REJECTED
        val anchor = importedAnchor ?: storedAnchor
        val anchorChanged = anchor != storedAnchor
        val editor = prefs.edit()
        var invalidateClient = false
        var bindingChanged = existing == null
        val result = try {
            if (existing != null) {
                if (existing != requested) return ImportResult.IDENTITY_MISMATCH
                // The wrapped key must still open (Keystore entry intact); never replace it.
                val key = prefs.getString(P_DB_KEY, null)?.let { secretBox.open(P_DB_KEY, it) }
                    ?: return ImportResult.EXISTING_DATA_WITHOUT_KEY
                key.fill(0)
                val profileChanged = openString(prefs, P_PROFILE) != material.profileJson ||
                    openString(prefs, P_HEADER) != material.headerJson
                val tokenChanged = openString(prefs, P_TOKEN) != credential.deviceToken
                bindingChanged = profileChanged || tokenChanged || anchorChanged
                if (profileChanged) {
                    // New vault material may mean a new epoch: require a fresh passphrase unlock.
                    editor.remove(P_KEY_CACHE)
                    invalidateClient = true
                }
                if (anchorChanged) invalidateClient = true
                ImportResult.UPDATED
            } else {
                if (prefs.contains(P_DB_KEY) || prefs.contains(P_KEY_CACHE) || hasDatabaseFiles(context)) {
                    return ImportResult.EXISTING_DATA_WITHOUT_KEY
                }
                check(client == null)
                val key = ByteArray(DATABASE_KEY_BYTES).also(SecureRandom()::nextBytes)
                try {
                    editor.putString(P_DB_KEY, secretBox.seal(P_DB_KEY, key))
                } finally {
                    key.fill(0)
                }
                editor.putString(P_IDENTITY, requested.encode())
                ImportResult.IMPORTED
            }
        } catch (_: GeneralSecurityException) {
            return ImportResult.STORAGE_ERROR
        } catch (_: IllegalStateException) {
            return ImportResult.STORAGE_ERROR
        }
        try {
            anchor?.let {
                editor.putString(P_ANCHOR_FLOOR, it.first.toString())
                    .putString(P_ANCHOR_FINGERPRINT, it.second)
            }
            editor.putString(P_TOKEN, secretBox.seal(P_TOKEN, credential.deviceToken.toByteArray(Charsets.UTF_8)))
                .putString(P_PROFILE, secretBox.seal(P_PROFILE, material.profileJson.toByteArray(Charsets.UTF_8)))
                .putString(P_HEADER, secretBox.seal(P_HEADER, material.headerJson.toByteArray(Charsets.UTF_8)))
        } catch (_: GeneralSecurityException) {
            return ImportResult.STORAGE_ERROR
        }
        if (!editor.commit()) {
            if (bindingChanged) retainFailedRetirementAfterCommit(checkNotNull(retirementToken))
            return ImportResult.STORAGE_ERROR
        }
        if (bindingChanged) generation++
        if (invalidateClient) {
            client?.dispose()
            client = null
            sharedKeysReady = false
        }
        // A new database always bootstraps from a snapshot before any live replay or effect.
        if (result == ImportResult.IMPORTED) GatewayStateStore(context).startBootstrap()
        if (anchor != null) {
            // The durable pin is already committed and the old owner retired. Never call public
            // open here: this transaction still owns the retirement fence.
            try {
                if (openUnchecked(context, retirementToken) == null) return ImportResult.STORAGE_ERROR
            } catch (_: Exception) {
                return ImportResult.STORAGE_ERROR
            }
        }
        return result
    }

    private fun retainFailedRetirementAfterCommit(token: Retirement) = synchronized(lock) {
        check(retirement === token)
        check(generation == token.generation && client === token.client)
        client?.dispose()
        client = null
        sharedKeysReady = false
        generation++
        retirement = Retirement(
            generation = generation,
            client = null,
            revokers = emptyList(),
            durableCommitRequired = true,
            state = RetirementState.COMMIT_FAILED,
        )
        lock.notifyAll()
    }

    private data class RetirementDecision(
        val wait: Boolean = false,
        val token: Retirement? = null,
        val result: ImportResult? = null,
    )

    /** This is a preflight only; the commit path revalidates every condition after waiting. */
    private fun wouldChangeGeneration(context: Context, credential: DeviceCredential, material: VaultMaterial): Boolean {
        val prefs = prefs(context)
        val existing = identity(prefs) ?: return true
        if (existing != Identity(credential.origin, credential.vaultId, credential.deviceId)) return false
        return try {
            (credential.anchor?.let { it.epochFloor to it.profileFingerprint }?.let { it != persistedAnchor(prefs) } == true) ||
                openString(prefs, P_PROFILE) != material.profileJson ||
                openString(prefs, P_HEADER) != material.headerJson ||
                openString(prefs, P_TOKEN) != credential.deviceToken
        } catch (_: GeneralSecurityException) {
            false
        } catch (_: IllegalStateException) {
            false
        }
    }

    /** Absent pairs are legacy v1; partial, mistyped or malformed metadata must never unpin. */
    private fun persistedAnchor(prefs: SharedPreferences): Pair<UInt, String>? {
        val values = prefs.all
        if (!values.containsKey(P_ANCHOR_FLOOR) && !values.containsKey(P_ANCHOR_FINGERPRINT)) return null
        val rawFloor = values[P_ANCHOR_FLOOR] as? String
        val floor = rawFloor?.takeIf { it.isNotEmpty() && it.all { c -> c in '0'..'9' } }?.toUIntOrNull()
        val fingerprint = values[P_ANCHOR_FINGERPRINT] as? String
        check(floor != null && floor > 0u && fingerprint != null &&
            fingerprint.length == 64 && fingerprint.all { it in '0'..'9' || it in 'a'..'f' })
        return floor to fingerprint
    }

    /**
     * Unlocks with the EXISTING shared vault passphrase (the one set when the vault was created),
     * then caches the opaque purpose keys under Keystore so background work never needs it again.
     */
    fun unlock(context: Context, passphrase: String): UnlockResult = synchronized(unlockLock) {
        val prefs = prefs(context)
        if (identity(prefs) == null) return UnlockResult.NOT_ENROLLED
        val opened = open(context) ?: return UnlockResult.DATABASE_UNAVAILABLE
        val (startGeneration, profile, header) = synchronized(lock) {
            Triple(
                generation,
                openString(prefs, P_PROFILE) ?: return UnlockResult.NOT_ENROLLED,
                openString(prefs, P_HEADER) ?: return UnlockResult.NOT_ENROLLED,
            )
        }
        val epoch = try {
            JSONObject(profile).strictUInt("key_epoch") ?: return UnlockResult.FAILED
        } catch (_: JSONException) {
            return UnlockResult.FAILED
        }
        return try {
            // Argon2 runs outside the owner lock so receivers are never blocked behind it.
            opened.unlock(profile, header, passphrase)
            // Only a manual passphrase+header unlock may activate the validated profile epoch
            // (idempotent when already active). Credential import and cached-key restore never do,
            // so a manual key rotation stays an explicit user action. Without this, keys for a
            // rotated profile install while the core's active epoch stays older and every command
            // is refused as STALE/EPOCH_NOT_ACTIVE.
            opened.activateVerifiedEpoch(epoch)
            val cache = opened.exportNativeKeyCacheForNativeStorage(epoch)
            val sealed = try { secretBox.seal(P_KEY_CACHE, cache) } finally { cache.fill(0) }
            synchronized(lock) {
                // A concurrent re-import may have replaced the client or vault material meanwhile.
                if (generation != startGeneration || client !== opened || openString(prefs, P_PROFILE) != profile) {
                    return UnlockResult.SUPERSEDED
                }
                if (!prefs.edit().putString(P_KEY_CACHE, sealed).commit()) return UnlockResult.FAILED
                sharedKeysReady = true
                rememberVerifiedSecret(context, identity(prefs) ?: return UnlockResult.SUPERSEDED, passphrase)
            }
            UnlockResult.UNLOCKED
        } catch (_: MobileBindingsException.WrongPassphrase) {
            UnlockResult.WRONG_PASSPHRASE
        } catch (_: MobileBindingsException) {
            UnlockResult.FAILED
        } catch (_: GeneralSecurityException) {
            UnlockResult.FAILED
        }
    }

    /**
     * Lazily repairs a missing hosted binding from protected checkpoint material. This performs only
     * pure passphrase checks against the checkpoint and current profile/header; it never unlocks the
     * active client, imports a key cache, activates an epoch, or uses an account session.
     */
    internal fun repairHostedVaultSecret(context: Context): Boolean {
        val recovery = synchronized(lock) {
            val prefs = prefs(context)
            val identity = identity(prefs) ?: return false
            if (identity.origin != HostedAccountClient.ORIGIN) return false
            HostedRecoveryIdentity(
                identity,
                openString(prefs, P_PROFILE) ?: return false,
                openString(prefs, P_HEADER) ?: return false,
                generation,
            )
        }
        val store = try {
            HostedProvisioningStorage.store(context)
        } catch (_: Exception) {
            return false
        }
        val checkpoint = try {
            HostedProvisioningStorage.readCheckpoint(store) ?: return false
        } catch (_: Exception) {
            return false
        }
        try {
            val provisioning = try {
                restoreHostedProvisioningForIdentity(
                    checkpoint,
                    recovery.identity.origin,
                    recovery.identity.vaultId,
                    recovery.identity.deviceId,
                )
            } catch (_: Exception) {
                return false
            }
            provisioning.use {
                val view = it.view()
                val candidate = try {
                    HostedProvisioningStorage.candidate(
                        store,
                        checkpoint,
                        recovery.identity.origin,
                        view.accountId,
                        recovery.identity.vaultId,
                        recovery.identity.deviceId,
                    ) ?: return false
                } catch (_: Exception) {
                    return false
                }
                try {
                    val phrase = candidate.concatToString()
                    if (!it.passphraseMatches(phrase)) return false
                    val currentMatches = try {
                        newNativeExistingOwnerEnrollmentClient(
                            recovery.identity.origin,
                            NativeEnrollmentClientKind.ANDROID,
                            "Android phone",
                            recovery.profile,
                            recovery.header,
                        ).use { owner -> owner.ownerPassphraseMatches(phrase) }
                    } catch (_: Exception) {
                        false
                    }
                    if (!currentMatches) return false

                    return synchronized(lock) {
                        val prefs = prefs(context)
                        if (generation != recovery.generation || identity(prefs) != recovery.identity ||
                            openString(prefs, P_PROFILE) != recovery.profile || openString(prefs, P_HEADER) != recovery.header
                        ) {
                            return@synchronized false
                        }
                        try {
                            HostedProvisioningStorage.commitVerified(
                                store,
                                checkpoint,
                                recovery.identity.origin,
                                view.accountId,
                                recovery.identity.vaultId,
                                recovery.identity.deviceId,
                                candidate,
                            )
                        } catch (_: Exception) {
                            false
                        }
                    }
                } finally {
                    candidate.fill('\u0000')
                }
            }
        } finally {
            checkpoint.fill(0)
        }
    }

    /** Called only after the core verified this exact phrase and the identity generation fence held. */
    private fun rememberVerifiedSecret(context: Context, identity: Identity, passphrase: String) {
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

    /** Simulates process death for tests: drops the in-memory owner without touching storage. */
    @VisibleForTesting
    internal fun closeForTest() {
        var token: Retirement? = null
        while (token == null) {
            val reserved = synchronized(lock) {
                if (retirement?.state == RetirementState.COMMIT_FAILED) return
                reserveRetirement()
            }
            if (reserved != null) {
                token = reserved
                continue
            }
            if (!waitForRetirement()) return
        }
        val retirementToken = checkNotNull(token)
        // Test teardown uses the production retirement path so no captured ticket survives a reset.
        if (!revoke(retirementToken)) {
            failRetirement(retirementToken)
            return
        }
        finishRetirement(retirementToken)
    }

    private fun importCachedKeys(prefs: SharedPreferences, opened: NativeClient): Boolean {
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

    private fun hasDatabaseFiles(context: Context): Boolean {
        return databaseFiles(context).any { it.exists() }
    }

    private fun databaseFiles(context: Context): List<File> {
        val db = databaseFile(context)
        return listOf("", "-wal", "-shm", "-journal").map { File(db.path + it) }
    }

    private fun archiveId(identity: Identity): String = MessageDigest.getInstance("SHA-256")
        .digest(identity.encode().toByteArray(Charsets.UTF_8)).joinToString("") { "%02x".format(it) }

    private fun openString(prefs: SharedPreferences, purpose: String): String? =
        prefs.getString(purpose, null)?.let { secretBox.open(purpose, it) }?.toString(Charsets.UTF_8)

    private fun identity(prefs: SharedPreferences): Identity? =
        prefs.getString(P_IDENTITY, null)?.split('\n')?.takeIf { it.size == 3 }?.let { Identity(it[0], it[1], it[2]) }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}
