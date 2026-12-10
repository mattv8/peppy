package dev.peppy.mobile.enrollment

import java.util.concurrent.AbstractExecutorService
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class QRScannerTest {
    private class QueuedExecutor(private val events: MutableList<String>) : AbstractExecutorService() {
        val tasks = mutableListOf<Runnable>()
        var stopped = false
        var reject = false
        override fun execute(command: Runnable) {
            if (reject || stopped) throw RejectedExecutionException()
            events.add("submit")
            tasks.add(command)
        }
        override fun shutdown() { events.add("shutdown"); stopped = true }
        override fun shutdownNow(): MutableList<Runnable> { shutdown(); return tasks }
        override fun isShutdown() = stopped
        override fun isTerminated() = stopped && tasks.isEmpty()
        override fun awaitTermination(timeout: Long, unit: TimeUnit) = isTerminated
    }

    @Test fun disposalClearsUnbindsAndQueuesCloseAfterAnalyzer() {
        val events = mutableListOf<String>()
        val executor = QueuedExecutor(events)
        val disposed = AtomicBoolean()
        executor.execute { events.add("analyze") }
        disposeAnalyzer(disposed, executor, { assertTrue(disposed.get()); events.add("clear") }, { events.add("unbind") }) {
            events.add("close")
        }
        assertEquals(listOf("submit", "clear", "unbind", "submit", "shutdown"), events)
        executor.tasks.forEach { it.run() }
        assertEquals(listOf("submit", "clear", "unbind", "submit", "shutdown", "analyze", "close"), events)
    }

    @Test fun rejectedCloseFallsBack() {
        val events = mutableListOf<String>()
        val executor = QueuedExecutor(events).apply { reject = true }
        val disposed = AtomicBoolean()
        disposeAnalyzer(disposed, executor, { events.add("clear") }, { events.add("unbind") }) { events.add("close") }
        assertEquals(listOf("clear", "unbind", "close", "shutdown"), events)
    }
}
