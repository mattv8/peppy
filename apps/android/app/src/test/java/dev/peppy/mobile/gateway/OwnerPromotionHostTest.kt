package dev.peppy.mobile.gateway

import dev.peppy.mobile.account.HostedSecureStore
import dev.peppy.mobile.account.commitSecurePreference
import dev.peppy.mobile.security.VaultSecretStore
import android.content.Context
import android.content.SharedPreferences
import androidx.test.core.app.ApplicationProvider
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClient
import uniffi.peppy_mobile_bindings.NoHandle
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicInteger

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class OwnerPromotionHostTest {
    private class Store(private val calls: MutableList<String>) : HostedSecureStore {
        val values = mutableMapOf<String, ByteArray>()
        var fail = false
        var failAfterCaching = false
        override fun read(key: String): ByteArray? {
            if (fail) throw IllegalStateException()
            return values[key]?.clone()
        }
        override fun write(key: String, value: ByteArray) {
            calls += "save"
            values[key] = value.clone()
            if (failAfterCaching) throw IllegalStateException("disk commit failed")
        }
        override fun remove(key: String) { values.remove(key) }
    }
    private class Client(private val calls: MutableList<String>) : OwnerPromotionClient {
        var error: Exception? = null
        var already = false
        override fun prepare(phrase: CharArray, core: NativeClient): String {
            calls += "prepare"
            error?.let { throw it }
            return "request"
        }
        override fun verify(body: String, vaultId: String, deviceId: String): Boolean {
            calls += "verify"
            return already
        }
    }
    private class Fixture(hosted: Boolean = false, session: String? = null) {
        val calls = mutableListOf<String>()
        val store = Store(calls)
        val client = Client(calls)
        var response: HttpResult? = HttpResult(200, "{}")
        var sentSession: String? = null
        val host = OwnerPromotionHost(client, OwnerPromotionTransport { body, accountSession ->
            calls += "post"
            assertEquals("request", body)
            sentSession = accountSession
            response
        }, VaultSecretStore(store), "vault", "device", { NativeClient(NoHandle) }, hosted, session)
    }

    @Test fun `prepares saves posts and wipes entered phrase`() = runBlocking {
        val f = Fixture()
        val phrase = "typed phrase".toCharArray()
        assertEquals(OwnerPromotionHost.Result.Promoted(false), f.host.promote(phrase, false))
        assertEquals(listOf("prepare", "save", "post", "verify"), f.calls)
        assertTrue(phrase.all { it == '\u0000' })
    }
    @Test fun `wrong phrase and secure store failure fail closed`() = runBlocking {
        val wrong = Fixture()
        wrong.client.error = MobileBindingsException.WrongPassphrase()
        val phrase = "bad".toCharArray()
        assertEquals(OwnerPromotionHost.Result.Failed("wrong-passphrase"), wrong.host.promote(phrase, false))
        assertEquals(listOf("prepare"), wrong.calls)
        assertTrue(phrase.all { it == '\u0000' })
        val unavailable = Fixture()
        unavailable.store.fail = true
        assertEquals(OwnerPromotionHost.Result.Failed("secure-store-unavailable"), unavailable.host.promote("phrase".toCharArray(), false))
        assertEquals(listOf("prepare"), unavailable.calls)
    }
    @Test fun `failed commit cached in memory never permits retry to post`() = runBlocking {
        val f = Fixture()
        f.store.failAfterCaching = true
        repeat(2) {
            assertEquals(OwnerPromotionHost.Result.Failed("secure-store-unavailable"), f.host.promote("phrase".toCharArray(), false))
        }
        assertTrue(f.store.values.isNotEmpty())
        assertFalse(f.calls.contains("post"))
    }
    @Test fun `failed preference commit evicts memory across host instances`() = runBlocking {
        val context = ApplicationProvider.getApplicationContext<Context>()
        val actual = context.getSharedPreferences("promotion-failed-commit-test", Context.MODE_PRIVATE)
        actual.edit().clear().commit()
        val failing = object : SharedPreferences by actual {
            override fun edit(): SharedPreferences.Editor {
                val editor = actual.edit()
                return object : SharedPreferences.Editor by editor {
                    override fun putString(key: String?, value: String?): SharedPreferences.Editor {
                        editor.putString(key, value)
                        return this
                    }
                    override fun commit(): Boolean {
                        editor.apply()
                        return false
                    }
                }
            }
        }
        val store = object : HostedSecureStore {
            override fun read(key: String) = failing.getString(key, null)?.toByteArray()
            override fun write(key: String, value: ByteArray) = commitSecurePreference(failing, key, value.toString(Charsets.UTF_8))
            override fun remove(key: String) { failing.edit().remove(key).apply() }
        }
        val calls = mutableListOf<String>()
        repeat(2) {
            val host = OwnerPromotionHost(Client(calls), OwnerPromotionTransport { _, _ ->
                calls += "post"
                HttpResult(200, "{}")
            }, VaultSecretStore(store), "vault", "device", { NativeClient(NoHandle) }, false, null)
            assertEquals(OwnerPromotionHost.Result.Failed("secure-store-unavailable"), host.promote("phrase".toCharArray(), false))
            assertFalse(actual.contains("vault-secret:v2:vault:device"))
        }
        assertFalse(calls.contains("post"))
    }
    @Test fun `overlapping hosts cannot post a secret from a failing commit`() {
        val actual = ApplicationProvider.getApplicationContext<Context>()
            .getSharedPreferences("promotion-overlapping-commit-test", Context.MODE_PRIVATE)
        actual.edit().clear().commit()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val secondPrepared = CountDownLatch(1)
        val posts = AtomicInteger()
        val failing = object : SharedPreferences by actual {
            override fun edit(): SharedPreferences.Editor {
                val editor = actual.edit()
                return object : SharedPreferences.Editor by editor {
                    override fun putString(key: String?, value: String?): SharedPreferences.Editor {
                        editor.putString(key, value)
                        return this
                    }
                    override fun commit(): Boolean {
                        editor.apply()
                        entered.countDown()
                        check(release.await(5, TimeUnit.SECONDS))
                        return false
                    }
                }
            }
        }
        fun host(second: Boolean): OwnerPromotionHost {
            val store = object : HostedSecureStore {
                override fun read(key: String) = failing.getString(key, null)?.toByteArray()
                override fun write(key: String, value: ByteArray) = commitSecurePreference(failing, key, value.toString(Charsets.UTF_8))
                override fun remove(key: String) { failing.edit().remove(key).apply() }
            }
            val client = object : OwnerPromotionClient {
                override fun prepare(phrase: CharArray, core: NativeClient): String {
                    if (second) secondPrepared.countDown()
                    return "request"
                }
                override fun verify(body: String, vaultId: String, deviceId: String) = false
            }
            return OwnerPromotionHost(client, OwnerPromotionTransport { _, _ ->
                posts.incrementAndGet()
                HttpResult(200, "{}")
            }, VaultSecretStore(store), "vault", "device", { NativeClient(NoHandle) }, false, null)
        }
        val executor = Executors.newFixedThreadPool(2)
        try {
            val first = executor.submit<OwnerPromotionHost.Result> { runBlocking { host(false).promote("phrase".toCharArray(), false) } }
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            val second = executor.submit<OwnerPromotionHost.Result> { runBlocking { host(true).promote("phrase".toCharArray(), false) } }
            assertTrue(secondPrepared.await(5, TimeUnit.SECONDS))
            try {
                fail("second host completed while the first commit was pending: ${second.get(250, TimeUnit.MILLISECONDS)}")
            } catch (_: TimeoutException) {
                // The second host must wait for the first commit and its rollback.
            }
            release.countDown()
            assertEquals(OwnerPromotionHost.Result.Failed("secure-store-unavailable"), first.get(5, TimeUnit.SECONDS))
            assertEquals(OwnerPromotionHost.Result.Failed("secure-store-unavailable"), second.get(5, TimeUnit.SECONDS))
            assertEquals(0, posts.get())
        } finally {
            release.countDown()
            executor.shutdownNow()
        }
    }
    @Test fun `read only and absent hosted session block all work`() = runBlocking {
        val readOnly = Fixture()
        assertEquals(OwnerPromotionHost.Result.Failed("operation_not_permitted"), readOnly.host.promote("phrase".toCharArray(), true))
        assertTrue(readOnly.calls.isEmpty())
        val hosted = Fixture(true)
        assertEquals(OwnerPromotionHost.Result.Failed("account-required"), hosted.host.promote("phrase".toCharArray(), false))
        assertTrue(hosted.calls.isEmpty())
    }
    @Test fun `hosted session and already owner are forwarded`() = runBlocking {
        val f = Fixture(true, "session")
        f.client.already = true
        assertEquals(OwnerPromotionHost.Result.Promoted(true), f.host.promote("phrase".toCharArray(), false))
        assertEquals("session", f.sentSession)
    }
    @Test fun `hosted authorization rejection requires account`() = runBlocking {
        val f = Fixture(true, "session")
        f.response = HttpResult(403, """{"code":"enrollment_unauthorized"}""")
        assertEquals(OwnerPromotionHost.Result.Failed("account-required"), f.host.promote("phrase".toCharArray(), false))
    }
    @Test fun `existing secret is never used or overwritten`() = runBlocking {
        val f = Fixture()
        val secrets = VaultSecretStore(f.store)
        assertTrue(secrets.saveIfMissing("vault", "device", "existing".toCharArray()))
        f.calls.clear()
        assertEquals(OwnerPromotionHost.Result.Promoted(false), f.host.promote("typed".toCharArray(), false))
        assertEquals(listOf("prepare", "post", "verify"), f.calls)
        val stored = secrets.read("vault", "device") as dev.peppy.mobile.security.StoredSecret.Present
        assertEquals("existing", String(stored.value))
        stored.value.fill('\u0000')
    }
    @Test fun `errors preserve saved secret and exact server codes`() = runBlocking {
        for ((response, expected) in listOf(
            HttpResult(202, "{}") to "enrollment",
            HttpResult(403, """{"code":"operation_not_permitted"}""") to "operation_not_permitted",
            HttpResult(429, """{"code":"promotion_limited"}""") to "promotion_limited",
            HttpResult(403, """{"code":"device_not_eligible"}""") to "device_not_eligible",
            HttpResult(403, """{"code":"invalid_admission_proof"}""") to "wrong-passphrase",
            HttpResult(409, """{"code":"stale_device_epoch"}""") to "stale_device_epoch",
            HttpResult(503, """{"code":"admission_key_unavailable"}""") to "admission_key_unavailable",
            HttpResult(403, """{"code":"foreign_vault"}""") to "foreign_vault",
            HttpResult(401, """{"code":"invalid_bearer"}""") to "invalid_bearer",
            null to "offline",
        )) {
            val f = Fixture()
            f.response = response
            assertEquals(OwnerPromotionHost.Result.Failed(expected), f.host.promote("phrase".toCharArray(), false))
            assertTrue(f.store.values.isNotEmpty())
        }
    }
}
