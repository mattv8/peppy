package dev.peppy.mobile.gateway

import uniffi.peppy_mobile_bindings.NativeAttachmentRetentionProtocolHeader
import uniffi.peppy_mobile_bindings.NativeClient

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
