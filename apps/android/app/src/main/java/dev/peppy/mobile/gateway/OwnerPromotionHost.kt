package dev.peppy.mobile.gateway

import dev.peppy.mobile.security.SecureStoreUnavailable
import dev.peppy.mobile.security.SaveSecretResult
import dev.peppy.mobile.security.VaultSecretStore
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.prepareOwnerPromotionRequest
import uniffi.peppy_mobile_bindings.verifyOwnerPromotionResponse

internal interface OwnerPromotionClient {
    fun prepare(phrase: CharArray, core: NativeClient): String
    fun verify(body: String, vaultId: String, deviceId: String): Boolean
}

internal class NativeOwnerPromotionClient(
    private val material: OwnerEnrollmentMaterial,
    private val token: String,
) : OwnerPromotionClient {
    override fun prepare(phrase: CharArray, core: NativeClient): String =
        prepareOwnerPromotionRequest(material.origin, material.vaultId, material.deviceId, material.profileJson,
            material.headerJson, token, phrase.concatToString(), core)

    override fun verify(body: String, vaultId: String, deviceId: String): Boolean =
        verifyOwnerPromotionResponse(body, vaultId, deviceId).alreadyOwner
}

internal fun interface OwnerPromotionTransport {
    fun post(body: String, accountSession: String?): HttpResult?
}

internal class OwnerPromotionHost(
    private val client: OwnerPromotionClient,
    private val transport: OwnerPromotionTransport,
    private val secrets: VaultSecretStore,
    private val vaultId: String,
    private val deviceId: String,
    private val nativeClient: () -> NativeClient?,
    private val hosted: Boolean,
    private val accountSession: String?,
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
) {
    sealed interface Result {
        data class Promoted(val alreadyOwner: Boolean) : Result
        data class Failed(val code: String) : Result
    }

    private val gate = Mutex()

    suspend fun promote(phrase: CharArray, accountReadOnly: Boolean): Result = try {
        gate.withLock {
            withContext(ioDispatcher) {
                if (accountReadOnly) return@withContext Result.Failed("operation_not_permitted")
                if (hosted && accountSession.isNullOrBlank()) return@withContext Result.Failed("account-required")
                val core = nativeClient() ?: return@withContext Result.Failed("lock-required")
                try {
                    val request = client.prepare(phrase, core)
                    if (secrets.saveIfMissingChecked(vaultId, deviceId, phrase) == SaveSecretResult.WRITE_FAILED)
                        return@withContext Result.Failed("secure-store-unavailable")
                    val response = try { transport.post(request, if (hosted) accountSession else null) } catch (_: java.io.IOException) { null }
                        ?: return@withContext Result.Failed("offline")
                    if (response.code != 200) return@withContext Result.Failed(responseFailure(response))
                    Result.Promoted(client.verify(response.body ?: return@withContext Result.Failed("enrollment"), vaultId, deviceId))
                } catch (_: MobileBindingsException.WrongPassphrase) {
                    Result.Failed("wrong-passphrase")
                } catch (_: MobileBindingsException.InvalidProfile) {
                    Result.Failed("stale_device_epoch")
                } catch (_: MobileBindingsException.KeysUnavailable) {
                    Result.Failed("lock-required")
                } catch (_: SecureStoreUnavailable) {
                    Result.Failed("secure-store-unavailable")
                } catch (_: Exception) {
                    Result.Failed("enrollment")
                }
            }
        }
    } finally {
        phrase.fill('\u0000')
    }

    private fun responseFailure(response: HttpResult): String = when (val code = response.errorCode) {
        "invalid_admission_proof" -> "wrong-passphrase"
        "enrollment_unauthorized" -> if (hosted) "account-required" else code
        "operation_not_permitted", "promotion_limited", "device_not_eligible", "stale_device_epoch",
        "admission_key_unavailable", "foreign_vault", "invalid_bearer" -> code
        else -> "enrollment"
    }
}
