package dev.peppy.mobile.pluginrules

import dev.peppy.mobile.security.DeviceAuthOutcome
import dev.peppy.mobile.security.DeviceAuthenticator
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test

class PluginRulesControllerTest {
    private val key = PluginRuleEntryKey("plugin", "writer")

    @Test fun aSecondChangeWhileAWriteIsBusyWritesNothing() {
        val release = CountDownLatch(1)
        val port = BlockingPort(release)
        val job = Job()
        val controller = PluginRulesController(port, CoroutineScope(Dispatchers.IO + job))

        controller.setEntry(key, false, NeverAuthenticator)
        controller.setEntry(key, false, NeverAuthenticator)
        release.countDown()
        job.complete()
        runBlocking { job.join() }

        assertEquals(listOf(key to false), port.entryWrites.toList())
    }

    private object NeverAuthenticator : DeviceAuthenticator {
        override suspend fun authenticate(): DeviceAuthOutcome = DeviceAuthOutcome.CANCELLED
    }

    private class BlockingPort(private val release: CountDownLatch) : PluginRulesPort {
        val entryWrites = CopyOnWriteArrayList<Pair<PluginRuleEntryKey, Boolean>>()

        override fun overview(nowMs: Long): PluginRulesOverview = PluginRulesOverview(masterEnabled = true, entries = emptyList())

        override fun setMasterEnabled(enabled: Boolean, nowMs: Long): PluginRulesOverview? = null

        override fun setEntryEnabled(key: PluginRuleEntryKey, enabled: Boolean, nowMs: Long): PluginRulesOverview? {
            release.await()
            entryWrites += key to enabled
            return PluginRulesOverview(masterEnabled = true, entries = emptyList())
        }

        override fun markEntryOpened(key: PluginRuleEntryKey) = Unit
    }
}
