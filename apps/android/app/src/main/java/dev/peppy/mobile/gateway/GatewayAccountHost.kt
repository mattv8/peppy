package dev.peppy.mobile.gateway

import android.content.Context
import dev.peppy.mobile.account.AndroidHostedSecureStore
import dev.peppy.mobile.account.HostedAccountClient
import dev.peppy.mobile.approval.ownerPhoneRequest
import dev.peppy.mobile.security.strictUInt
import dev.peppy.mobile.security.VaultSecretStore
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import dev.peppy.mobile.attachments.AttachmentStorageCleanup
import dev.peppy.mobile.attachments.AttachmentStorageLoad
import dev.peppy.mobile.attachments.AttachmentStorageSnapshot
import dev.peppy.mobile.attachments.AttachmentStorageUnavailableReason
import dev.peppy.mobile.diagnostics.DiagnosticsController
import java.util.UUID
import org.json.JSONArray
import org.json.JSONObject
import uniffi.peppy_mobile_bindings.NativeDeviceRetentionAvailability
import uniffi.peppy_mobile_bindings.NativeStorageCleanupState
import uniffi.peppy_mobile_bindings.NativeStorageCleanupUnavailableReason
import uniffi.peppy_mobile_bindings.attachmentRetentionResponseReadLimitBytes
import uniffi.peppy_mobile_bindings.attachmentRetentionStatusRequest
import uniffi.peppy_mobile_bindings.classifyDeviceRetentionAvailability
import uniffi.peppy_mobile_bindings.parseAttachmentRetentionStatus

internal enum class DevicePresenceState { CONNECTED, SEEN, NEVER, UNKNOWN }
internal data class DevicePresence(val state: DevicePresenceState, val lastSeenAgeSeconds: Long?)
internal data class GatewayAccountDevice(
    val id: String, val role: String, val revoked: Boolean, val keyEpoch: Long,
    val name: String? = null, val kind: String? = null, val presence: DevicePresence? = null,
)
internal data class GatewayAccountState(val self: GatewayAccountDevice, val devices: List<GatewayAccountDevice>)
internal sealed interface RenameResult {
    data object Renamed : RenameResult
    data object InvalidName : RenameResult
    data object Failed : RenameResult
}

/** Authenticated account boundary. Credentials stay inside NativeGateway / GatewayHttp. */
internal object GatewayAccountHost {
    internal data class AttachmentStorageScope(val value: String, val identity: GatewayAccountIdentity)

    /** Called only by an IO coroutine; it captures the account identity before credentials are used. */
    fun attachmentStorageScope(context: Context): AttachmentStorageScope? {
        val identity = NativeGateway.accountIdentity(context) ?: return null
        if (!NativeGateway.isCurrentAccountIdentity(context, identity)) return null
        val value = "${identity.origin}\n${identity.vaultId}\n${identity.deviceId}\n${identity.generation}"
        return AttachmentStorageScope(UUID.nameUUIDFromBytes(value.toByteArray(Charsets.UTF_8)).toString(), identity)
    }

    fun loadAttachmentStorage(context: Context, scope: AttachmentStorageScope): AttachmentStorageLoad? {
        val request = attachmentRetentionStatusRequest()
        val credential = NativeGateway.currentAccountCredential(context, scope.identity) ?: return null
        val result = try {
            GatewayHttp(credential.origin, credential.bearerToken).retentionRequest(
                request, attachmentRetentionResponseReadLimitBytes(),
            )
        } catch (_: Exception) {
            return if (NativeGateway.isCurrentAccountIdentity(context, scope.identity)) AttachmentStorageLoad.TemporarilyUnavailable else null
        }
        if (!NativeGateway.isCurrentAccountIdentity(context, scope.identity)) return null
        if (result.code == request.expectedSuccessStatus.toInt()) {
            val status = try { parseAttachmentRetentionStatus(result.body ?: return AttachmentStorageLoad.TemporarilyUnavailable) } catch (_: Exception) { return AttachmentStorageLoad.TemporarilyUnavailable }
            return AttachmentStorageLoad.Available(
                AttachmentStorageSnapshot(status.usedBytes, status.limitBytes, status.baseBytes, status.cleanupState.toUiCleanup(), status.cleanupUnavailableReason?.toUiUnavailableReason()),
            )
        }
        if (result.code == 401) return AttachmentStorageLoad.AuthorizationFailure
        return when (classifyDeviceRetentionAvailability(result.code.toUShort(), result.body ?: "")) {
            NativeDeviceRetentionAvailability.UNSUPPORTED -> AttachmentStorageLoad.Unsupported
            NativeDeviceRetentionAvailability.TEMPORARILY_UNAVAILABLE -> AttachmentStorageLoad.TemporarilyUnavailable
            NativeDeviceRetentionAvailability.OTHER -> AttachmentStorageLoad.OrdinaryFailure
        }
    }

    fun pushConfig(context: Context): HttpResult {
        val http = currentAccountHttp(context) ?: throw java.io.IOException("not enrolled")
        return http.get("/v1/devices/self/push-config")
    }
    /** Uses the credential captured with the cleanup record; delayed cleanup cannot borrow new auth. */
    fun deleteWakeRoute(origin: String, bearerToken: String, routeId: String): HttpResult {
        if (!UUID_RE.matches(routeId)) throw java.io.IOException("invalid route")
        return GatewayHttp(origin, bearerToken).deleteJson("/v1/devices/self/wake-route?route_id=$routeId", "{}")
    }
    fun load(context: Context): GatewayAccountState? {
        val credential = NativeGateway.accountCredential(context) ?: return null
        val http = GatewayHttp(credential.origin, credential.bearerToken)
        val result = try { http.get("/v1/devices") } catch (_: Exception) { return null }
        if (!result.ok) return null
        return try {
            val list = JSONObject(result.body ?: return null).getJSONArray("devices").devices()
            val self = list.firstOrNull { it.id == credential.deviceId } ?: return null
            GatewayAccountState(self, list)
        } catch (_: Exception) { null }
    }

    fun loadOwnerPromotionSupported(context: Context): Boolean {
        val credential = NativeGateway.accountCredential(context) ?: return false
        return try {
            val result = GatewayHttp(credential.origin, credential.bearerToken).get("/v1/vault")
            result.ok && JSONObject(result.body ?: "{}").optBoolean("owner_promotion", false) &&
                NativeGateway.currentAccountCredential(context, credential) != null
        } catch (_: Exception) { false }
    }

    /** Captures and verifies fresh vault material and credentials off the main thread. */
    suspend fun createOwnerPromotionHost(context: Context, accountSession: String?): OwnerPromotionHost? = withContext(Dispatchers.IO) {
        val saved = NativeGateway.ownerEnrollmentMaterial(context) ?: return@withContext null
        val credential = NativeGateway.accountCredential(context) ?: return@withContext null
        if (credential.origin != saved.origin || credential.vaultId != saved.vaultId || credential.deviceId != saved.deviceId) return@withContext null
        val response = try { GatewayHttp(credential.origin, credential.bearerToken).get("/v1/vault") } catch (_: Exception) { return@withContext null }
        if (!response.ok) return@withContext null
        val material = try {
            val vault = JSONObject(response.body ?: return@withContext null)
            val profile = vault.getJSONObject("public_key_profile")
            val epoch = vault.strictUInt("key_epoch") ?: return@withContext null
            if (vault.getString("vault_id") != credential.vaultId || vault.getString("device_id") != credential.deviceId ||
                profile.getString("vault_id") != credential.vaultId || profile.strictUInt("key_epoch") != epoch) return@withContext null
            val header = String(java.util.Base64.getMimeDecoder().decode(vault.getString("encrypted_vault_check_header")), Charsets.UTF_8)
            JSONObject(header)
            OwnerEnrollmentMaterial(saved.origin, saved.vaultId, saved.deviceId, profile.toString(), header, saved.retentionProtocolHeader)
        } catch (_: Exception) { return@withContext null }
        OwnerPromotionHost(
            NativeOwnerPromotionClient(material, credential.bearerToken),
            OwnerPromotionTransport { body, session ->
                val current = NativeGateway.currentAccountCredential(context, credential) ?: return@OwnerPromotionTransport null
                ownerPhoneRequest(current, "POST", "/v1/enrollment/promote-owner", body, session, material.retentionProtocolHeader)
                    ?.let { HttpResult(it.status, it.body) }
            },
            VaultSecretStore(AndroidHostedSecureStore(context)), material.vaultId, material.deviceId,
            { NativeGateway.open(context) }, material.origin == HostedAccountClient.ORIGIN, accountSession,
        )
    }

    fun revoke(context: Context, target: String): Boolean {
        val credential = NativeGateway.accountCredential(context) ?: return false
        if (!UUID_RE.matches(target)) return false
        val http = GatewayHttp(credential.origin, credential.bearerToken)
        val result = try { http.postJson("/v1/devices/$target/revoke", "{}") } catch (_: Exception) { return false }
        // A credential can be replaced while the request is in flight.  Never archive the newer
        // enrollment merely because an earlier identity successfully revoked itself.
        val stillCurrent = NativeGateway.accountCredential(context)
        return if (target == credential.deviceId) {
            val expectedIdentity = stillCurrent?.let { it.deviceId == credential.deviceId && it.bearerToken == credential.bearerToken } == true
            // A self-revoke can commit before a connection drops.  A now-invalid token (401) or a
            // 409 with errorCode "device_already_revoked" is evidence sufficient to stop this exact
            // identity.  A 409 "last_active_owner" is a refusal that leaves the owner active, so it
            // must not wipe auto-share or archive.  Do not apply this inference to another device's revoke.
            val revokedSelf = expectedIdentity && (result.ok || result.code == 401 || (result.code == 409 && result.errorCode == "device_already_revoked"))
            // Auto-share is wiped before the archive, so a failed local archive cannot leave it armed.
            if (revokedSelf) DiagnosticsController.wipeAutoShareIfInitialized()
            revokedSelf && NativeGateway.archiveEnrollment(context)
        } else result.ok
    }

    fun rename(context: Context, target: String, name: String): RenameResult {
        val trimmed = name.trim()
        if (!isValidDeviceName(trimmed)) return RenameResult.InvalidName
        if (!UUID_RE.matches(target)) return RenameResult.Failed
        val credential = NativeGateway.accountCredential(context) ?: return RenameResult.Failed
        val http = GatewayHttp(credential.origin, credential.bearerToken)
        val result = try { http.putJson("/v1/devices/$target/name", JSONObject().put("name", trimmed).toString()) } catch (_: Exception) { return RenameResult.Failed }
        return when {
            result.ok -> RenameResult.Renamed
            result.code == 400 && result.errorCode == "invalid_device_name" -> RenameResult.InvalidName
            else -> RenameResult.Failed
        }
    }

    private fun isValidDeviceName(trimmed: String) =
        trimmed.isNotEmpty() && trimmed.toByteArray(Charsets.UTF_8).size <= 128 && trimmed.none { it.isISOControl() }

    fun deleteVault(context: Context): Boolean {
        val credential = NativeGateway.accountCredential(context) ?: return false
        val http = GatewayHttp(credential.origin, credential.bearerToken)
        val result = try { http.deleteJson("/v1/vault", JSONObject().put("vault_id", credential.vaultId).toString()) } catch (_: Exception) { return false }
        val stillCurrent = NativeGateway.accountCredential(context)
        val confirmed = result.ok && stillCurrent?.let { it.deviceId == credential.deviceId && it.bearerToken == credential.bearerToken } == true
        // Auto-share is wiped before the archive, so a failed local archive cannot leave it armed.
        if (confirmed) DiagnosticsController.wipeAutoShareIfInitialized()
        return confirmed && NativeGateway.archiveEnrollment(context)
    }

    fun publishWake(context: Context, routeId: String, wakeCredential: String) {
        val identity = NativeGateway.accountIdentity(context) ?: throw java.io.IOException("not enrolled")
        val credential = NativeGateway.currentAccountCredential(context, identity) ?: throw java.io.IOException("not enrolled")
        publishWake(credential.origin, credential.bearerToken, routeId, wakeCredential)
    }
    /** Publishes only with the credential captured by the matching relay operation. */
    fun publishWake(origin: String, bearerToken: String, routeId: String, wakeCredential: String) {
        val body = JSONObject().put("route_id", routeId).put("wake_credential", wakeCredential).toString()
        if (!GatewayHttp(origin, bearerToken).putJson("/v1/devices/self/wake-route", body).ok) {
            throw java.io.IOException("route publisher rejected")
        }
    }

    private fun JSONArray.devices() = buildList {
        for (index in 0 until length()) {
            val item = getJSONObject(index); val id = item.getString("device_id")
            val role = item.getString("role").takeIf { it == "owner" || it == "gateway" || it == "device" } ?: continue
            if (!UUID_RE.matches(id)) continue
            add(
                GatewayAccountDevice(
                    id, role, item.optBoolean("revoked"), item.optLong("key_epoch", 0),
                    name = item.optTrimmedString("name"),
                    kind = item.optTrimmedString("kind"),
                    presence = item.devicePresence(),
                ),
            )
        }
    }
    private fun JSONObject.optTrimmedString(key: String): String? =
        if (isNull(key)) null else optString(key).trim().takeIf { it.isNotEmpty() }
    private fun JSONObject.devicePresence(): DevicePresence? {
        val presence = optJSONObject("presence") ?: return null
        val state = when (presence.optString("state")) {
            "connected" -> DevicePresenceState.CONNECTED
            "seen" -> DevicePresenceState.SEEN
            "never" -> DevicePresenceState.NEVER
            else -> DevicePresenceState.UNKNOWN
        }
        val ageSeconds = (presence.opt("last_seen_age_seconds") as? Number)?.toLong()?.takeIf { it >= 0 }
        return DevicePresence(state, ageSeconds)
    }
    private val UUID_RE = Regex("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", RegexOption.IGNORE_CASE)

    private fun currentAccountHttp(context: Context, identity: GatewayAccountIdentity? = NativeGateway.accountIdentity(context)): GatewayHttp? {
        val captured = identity ?: return null
        return NativeGateway.currentAccountHttp(context, captured)
            ?: NativeGateway.currentAccountCredential(context, captured)?.let { GatewayHttp(it.origin, it.bearerToken) }
    }
}

private fun NativeStorageCleanupState.toUiCleanup() = when (this) {
    NativeStorageCleanupState.DISABLED -> AttachmentStorageCleanup.DISABLED
    NativeStorageCleanupState.BLOCKED -> AttachmentStorageCleanup.BLOCKED
    NativeStorageCleanupState.PENDING -> AttachmentStorageCleanup.PENDING
    NativeStorageCleanupState.AVAILABLE -> AttachmentStorageCleanup.AVAILABLE
}

private fun NativeStorageCleanupUnavailableReason.toUiUnavailableReason() = when (this) {
    NativeStorageCleanupUnavailableReason.UNKNOWN -> AttachmentStorageUnavailableReason.UNKNOWN
    NativeStorageCleanupUnavailableReason.DEVICE_NOT_READY -> AttachmentStorageUnavailableReason.DEVICE_NOT_READY
    NativeStorageCleanupUnavailableReason.READ_ONLY -> AttachmentStorageUnavailableReason.READ_ONLY
    NativeStorageCleanupUnavailableReason.ENTITLEMENT_UNAVAILABLE -> AttachmentStorageUnavailableReason.ENTITLEMENT_UNAVAILABLE
    NativeStorageCleanupUnavailableReason.PROVIDER_RECONCILIATION_PENDING -> AttachmentStorageUnavailableReason.PROVIDER_RECONCILIATION_PENDING
    NativeStorageCleanupUnavailableReason.BILLING_MUTATION_PENDING -> AttachmentStorageUnavailableReason.BILLING_MUTATION_PENDING
    NativeStorageCleanupUnavailableReason.CLEANUP_DISABLED -> AttachmentStorageUnavailableReason.CLEANUP_DISABLED
}
