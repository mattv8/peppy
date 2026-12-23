package dev.peppy.mobile.googlemessages

import android.Manifest
import android.app.Application
import android.app.Notification
import android.app.NotificationManager
import androidx.test.core.app.ApplicationProvider
import androidx.work.Configuration
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.WorkManagerTestInitHelper
import java.util.UUID
import dev.peppy.mobile.R
import dev.peppy.mobile.RcsReadWake
import dev.peppy.mobile.GatewayEnqueueCause
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField
import dev.peppy.mobile.gateway.GatewayTestBase
import dev.peppy.mobile.gateway.NativeGateway
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONObject
import org.junit.After
import org.junit.Before
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.Rule
import org.junit.rules.TestWatcher
import org.junit.runner.Description
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ServiceController
import org.robolectric.annotation.Config
import dev.peppy.mobile.RemoteMessagingRuntime
import dev.peppy.mobile.googlemessages.live.LiveTypingCredentials
import dev.peppy.mobile.googlemessages.live.LiveTypingListener
import uniffi.peppy_mobile_bindings.NativeIncomingSms
import uniffi.peppy_mobile_bindings.NativeLiveClock
import uniffi.peppy_mobile_bindings.NativeRcsEligibilityPublication
import uniffi.peppy_mobile_bindings.NativeRcsReactionEntry
import uniffi.peppy_mobile_bindings.NativeLiveEnableContext
import uniffi.peppy_mobile_bindings.NativeLiveOutbound
import uniffi.peppy_mobile_bindings.NativeLiveOutcome
import uniffi.peppy_mobile_bindings.NativeTypingState
import uniffi.peppy_mobile_bindings.NativeRcsContextExpectation
import uniffi.peppy_mobile_bindings.NativeRcsIngestOutcome
import uniffi.peppy_mobile_bindings.NativeRcsObservationProvenance
import uniffi.peppy_mobile_bindings.NativeRcsReceiveContext
import uniffi.peppy_mobile_bindings.NativeRcsReceiveOwner
import uniffi.peppy_mobile_bindings.NativeRcsLinkState
import uniffi.peppy_mobile_bindings.NativeRcsLinkStatus
import uniffi.peppy_mobile_bindings.NativeGroupCarrierRouteProbe
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeAttemptDecision
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeJob
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeOutcome
import uniffi.peppy_mobile_bindings.NativeGroupNameChangeRefusal
import uniffi.peppy_mobile_bindings.NativePendingGroupCarrierRoute
import uniffi.peppy_mobile_bindings.NativeReactionAction
import uniffi.peppy_mobile_bindings.NativeReactionAttemptDecision
import uniffi.peppy_mobile_bindings.NativeReactionJob
import uniffi.peppy_mobile_bindings.NativeReactionJobsReport
import uniffi.peppy_mobile_bindings.NativeReactionOutcome
import uniffi.peppy_mobile_bindings.NativeReactionRefusal

@Target(AnnotationTarget.FUNCTION)
@Retention(AnnotationRetention.RUNTIME)
private annotation class Unenrolled

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = LinkTestApplication::class)
class GoogleMessagesLinkServiceTest : GatewayTestBase() {
    private var unenrolled = false
    private val serviceControllers = mutableListOf<ServiceController<GoogleMessagesLinkService>>()
    private val typingBridgeExecutors = mutableListOf<ExecutorService>()
    @Test fun `text candidates append group probe but media candidates do not`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        var listing = 0
        val probe = NativePendingGroupCarrierRoute(listOf(NativeGroupCarrierRouteProbe("group", "chat", "sim")), 0u)
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(groupRouteListing = {
            when (listing) {
                0 -> null
                1 -> probe
                else -> error("listing failed")
            }
        })
        val controller = createService()
        try {
            fun candidates(name: String): List<RcsNativeCommand> {
                val work = GoogleMessagesLinkService::class.java.getDeclaredField(name)
                    .apply { isAccessible = true }.get(controller.get())
                @Suppress("UNCHECKED_CAST")
                val read = RcsNativeSendWork::class.java.getDeclaredField("candidates")
                    .apply { isAccessible = true }.get(work) as () -> List<RcsNativeCommand>
                return read()
            }
            val ordinary = candidates("nativeRcsSendWork")
            listing = 1
            val text = candidates("nativeRcsSendWork")
            assertEquals(ordinary + RcsNativeCommand("group", "chat", "", "sim"), text)
            assertEquals(1, text.count { it.carrierRouteSubscriptionId != null })
            assertTrue(candidates("mediaRcsSendWork").none { it.carrierRouteSubscriptionId != null })
            listing = 2
            assertEquals(ordinary, candidates("nativeRcsSendWork"))
        } finally { controller.destroy() }
    }

    @Test fun `route success requests gateway handoff without one to one side effects`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        WorkManagerTestInitHelper.initializeTestWorkManager(context, Configuration.Builder().setExecutor(SynchronousExecutor()).build())
        var publications = 0
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            nativeSendExecution = { _, _ -> RcsNativeSendOutcome.CARRIER_ONLY },
            eligibilityPortFactory = { publications++; CountingEligibilityPort() },
        )
        val controller = createService()
        try {
            val service = controller.get()
            fun field(name: String) = GoogleMessagesLinkService::class.java.getDeclaredField(name)
                .apply { isAccessible = true }.get(service)
            val sharedTasks = mutableListOf<() -> Unit>()
            val groupTasks = mutableListOf<() -> Unit>()
            GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> sharedTasks += task }, { true }, {}))
            GoogleMessagesLinkService::class.java.getDeclaredField("groupBlockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> groupTasks += task }, { true }, {}))
            val records = mutableListOf<String>()
            val send = GoogleMessagesLinkService::class.java.getDeclaredMethod("runNativeRcsSend", RcsNativeCommand::class.java)
                .apply { isAccessible = true }
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
                send.invoke(service, RcsNativeCommand("group", "chat", "", "sim"))
            }
            val budget = field("groupCarrierRouteBudget") as GroupCarrierRouteBudget
            assertTrue(budget.spend("group"))
            assertTrue(budget.spend("group"))
            assertFalse(budget.spend("group"))
            assertTrue((field("carrierHandoffRequested") as AtomicBoolean).get())
            val enqueues = records.filter { it.startsWith("event=${SyncTraceEvent.GATEWAY_ENQUEUE.code} ") }
            assertEquals(1, enqueues.size)
            assertTrue(enqueues.single().split(" ").contains("${SyncTraceField.REASON.code}=${GatewayEnqueueCause.RCS_SEND.code}"))
            assertTrue(sharedTasks.isEmpty())
            assertTrue(groupTasks.isEmpty())
            val tracker = field("carrierProofWakes") as CarrierProofWakeTracker
            val entries = CarrierProofWakeTracker::class.java.getDeclaredField("consecutive").apply { isAccessible = true }
                .get(tracker) as Map<*, *>
            assertFalse(entries.containsKey("group"))
            assertEquals(0, publications)
        } finally {
            controller.destroy()
            WorkManagerTestInitHelper.closeWorkDatabase()
        }
    }
    @Test fun `a held native send arms no blocked-send retry and schedules no gateway pass`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        WorkManagerTestInitHelper.initializeTestWorkManager(context, Configuration.Builder().setExecutor(SynchronousExecutor()).build())
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            nativeSendExecution = { _, _ -> RcsNativeSendOutcome.HELD },
            eligibilityPortFactory = { CountingEligibilityPort() },
        )
        val controller = createService()
        try {
            val service = controller.get()
            val sharedTasks = mutableListOf<() -> Unit>()
            val groupTasks = mutableListOf<() -> Unit>()
            GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> sharedTasks += task }, { true }, {}))
            GoogleMessagesLinkService::class.java.getDeclaredField("groupBlockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> groupTasks += task }, { true }, {}))
            val records = mutableListOf<String>()
            val send = GoogleMessagesLinkService::class.java.getDeclaredMethod("runNativeRcsSend", RcsNativeCommand::class.java)
                .apply { isAccessible = true }
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
                send.invoke(service, RcsNativeCommand("held", "chat", "+15550100"))
            }
            assertTrue(sharedTasks.isEmpty())
            assertTrue(groupTasks.isEmpty())
            assertTrue(records.none { it.startsWith("event=${SyncTraceEvent.GATEWAY_ENQUEUE.code} ") })
        } finally {
            controller.destroy()
            WorkManagerTestInitHelper.closeWorkDatabase()
        }
    }

    @Test fun `a held group route probe spends no probe budget, arms no retry and hands off nothing`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        WorkManagerTestInitHelper.initializeTestWorkManager(context, Configuration.Builder().setExecutor(SynchronousExecutor()).build())
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            nativeSendExecution = { _, _ -> RcsNativeSendOutcome.HELD },
            eligibilityPortFactory = { CountingEligibilityPort() },
        )
        val controller = createService()
        try {
            val service = controller.get()
            val sharedTasks = mutableListOf<() -> Unit>()
            val groupTasks = mutableListOf<() -> Unit>()
            GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> sharedTasks += task }, { true }, {}))
            GoogleMessagesLinkService::class.java.getDeclaredField("groupBlockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ _, task -> groupTasks += task }, { true }, {}))
            val send = GoogleMessagesLinkService::class.java.getDeclaredMethod("runNativeRcsSend", RcsNativeCommand::class.java)
                .apply { isAccessible = true }
            send.invoke(service, RcsNativeCommand("group", "chat", "", "sim"))

            val budget = GoogleMessagesLinkService::class.java.getDeclaredField("groupCarrierRouteBudget")
                .apply { isAccessible = true }.get(service) as GroupCarrierRouteBudget
            repeat(3) { assertTrue(budget.spend("group")) }
            assertFalse(budget.spend("group"))
            assertFalse((GoogleMessagesLinkService::class.java.getDeclaredField("carrierHandoffRequested")
                .apply { isAccessible = true }.get(service) as AtomicBoolean).get())
            assertTrue(sharedTasks.isEmpty())
            assertTrue(groupTasks.isEmpty())
        } finally {
            controller.destroy()
            WorkManagerTestInitHelper.closeWorkDatabase()
        }
    }

    @Test fun `a held native send is a no-op on the retry backoff, not progress`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        WorkManagerTestInitHelper.initializeTestWorkManager(context, Configuration.Builder().setExecutor(SynchronousExecutor()).build())
        val outcomes = mutableListOf(RcsNativeSendOutcome.REFUSED, RcsNativeSendOutcome.HELD, RcsNativeSendOutcome.REFUSED)
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            nativeSendExecution = { _, _ -> outcomes.removeAt(0) },
            eligibilityPortFactory = { CountingEligibilityPort() },
        )
        val controller = createService()
        try {
            val service = controller.get()
            val delays = mutableListOf<Long>()
            val sharedTasks = mutableListOf<() -> Unit>()
            GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }
                .set(service, BlockedSendRetry({ delay, task -> delays += delay; sharedTasks += task }, { true }, {}))
            val send = GoogleMessagesLinkService::class.java.getDeclaredMethod("runNativeRcsSend", RcsNativeCommand::class.java)
                .apply { isAccessible = true }
            val records = mutableListOf<String>()
            val command = RcsNativeCommand("held", "chat", "+15550100")
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
                send.invoke(service, command)
                sharedTasks.removeAt(0).invoke()
                send.invoke(service, command)
                assertTrue(sharedTasks.isEmpty())
                send.invoke(service, command)
            }

            assertEquals(listOf(15_000L, 30_000L), delays)
            assertTrue(records.none { it.startsWith("event=${SyncTraceEvent.GATEWAY_ENQUEUE.code} ") })
        } finally {
            controller.destroy()
            WorkManagerTestInitHelper.closeWorkDatabase()
        }
    }

    @Test fun `group refusal does not rearm readiness on persistent failure`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        val service = controller.get()
        val groupTasks = mutableListOf<() -> Unit>()
        val sharedTasks = mutableListOf<() -> Unit>()
        val shared = BlockedSendRetry({ _, task -> sharedTasks += task }, { true }, {})
        val group = BlockedSendRetry({ _, task -> groupTasks += task }, { true }, { shared.stillBlocked() })
        GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }.set(service, shared)
        GoogleMessagesLinkService::class.java.getDeclaredField("groupBlockedSendRetry").apply { isAccessible = true }.set(service, group)
        val send = GoogleMessagesLinkService::class.java.getDeclaredMethod("runNativeRcsSend", RcsNativeCommand::class.java).apply { isAccessible = true }
        send.invoke(service, RcsNativeCommand("group", "chat", "", "sim"))
        assertEquals(1, groupTasks.size)
        groupTasks.removeAt(0).invoke()
        assertTrue(groupTasks.isEmpty())
        assertTrue(sharedTasks.isEmpty())
        controller.destroy()
    }
    @Test fun `proof blocked wake refills active service budget`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        var elapsed = 0L
        LinkTestDeps.service = (LinkTestDeps.service ?: LinkServiceDeps.DEFAULTS).copy(elapsedRealtime = { elapsed })
        val controller = createService()
        val field = GoogleMessagesLinkService::class.java.getDeclaredField("groupCarrierRouteBudget").apply { isAccessible = true }
        val budget = field.get(controller.get()) as GroupCarrierRouteBudget
        repeat(3) { assertTrue(budget.spend("group")) }
        assertFalse(budget.admits("group"))
        GoogleMessagesLinkService.registerSendWake()
        elapsed = 600_000L
        dev.peppy.mobile.RcsSendWake.notifyProofBlocked(setOf("group"))
        assertTrue(budget.admits("group"))
        controller.destroy()
        dev.peppy.mobile.RcsSendWake.notifyProofBlocked(setOf("group"))
    }
    @get:Rule val enrollmentRule = object : TestWatcher() {
        override fun starting(description: Description) {
            unenrolled = description.getAnnotation(Unenrolled::class.java) != null
        }
    }
    @Test fun `carrier proof wake starts sends but receive only on command progress`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        val calls = mutableListOf<String>()
        for (field in listOf("nativeRcsSendWork", "mediaRcsSendWork", "mediaRcsReceiveWork", "reactionWork", "groupMemberChangeWork", "groupNameChangeWork")) {
            val work = RcsNativeSendWork(
                enabled = { true }, candidates = { calls += field; emptyList() },
                execute = {}, current = { true }, executor = Executor(Runnable::run),
            )
            GoogleMessagesLinkService::class.java.getDeclaredField(field).apply { isAccessible = true }.set(controller.get(), work)
        }
        try {
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = false)
            assertEquals(listOf("nativeRcsSendWork", "mediaRcsSendWork"), calls)
            calls.clear()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            assertEquals(listOf("nativeRcsSendWork", "mediaRcsSendWork", "mediaRcsReceiveWork", "reactionWork", "groupMemberChangeWork", "groupNameChangeWork"), calls)
        } finally { controller.destroy() }
    }
    @Test fun `journaled command wake starts media discovery without service restart`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        var sent = 0
        val work = RcsNativeSendWork(
            enabled = { true }, candidates = { listOf(RcsNativeCommand("media-command", "conversation", "peer")) },
            execute = { sent++ }, current = { true }, executor = Executor(Runnable::run),
        )
        GoogleMessagesLinkService::class.java.getDeclaredField("mediaRcsSendWork").apply { isAccessible = true }.set(controller.get(), work)
        try {
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            assertEquals(1, sent)
        } finally { controller.destroy() }
    }

    @Test fun `a read markers event delivered through the captured host starts exactly one marker run and no other work`() {
        val app = ApplicationProvider.getApplicationContext<Application>()
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        val typing = QueueExecutor()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications, bootstrapExecutor = bootstrap, typingExecutor = typing,
        )
        LinkTestDeps.callbackExecutor = Executor(Runnable::run)
        lateinit var host: LinkHost
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, callback: LinkHost): LinkHandle {
                host = callback
                return StatusHandle(UNLINKED_STATUS)
            }
        }
        LinkTestDeps.storeFactory = { EmptyStore }
        val controller = createService()
        val starts = mutableListOf<String>()
        GoogleMessagesLinkService::class.java.getDeclaredField("readMarkerWork").apply { isAccessible = true }.set(
            controller.get(),
            RcsNativeSendWork(
                enabled = { true }, candidates = { starts += "marker"; emptyList() },
                execute = {}, current = { true }, executor = Executor(Runnable::run),
            ),
        )
        try {
            LinkRuntime.handle(app)
            val changesBefore = LinkRuntime.changes.value
            val queuesBefore = listOf(notifications.size, bootstrap.size, typing.size)

            host.eventOwned("read", "markers", 0L, 0L, 0L)

            assertEquals(listOf("marker"), starts)
            assertEquals(queuesBefore, listOf(notifications.size, bootstrap.size, typing.size))
            assertEquals(changesBefore, LinkRuntime.changes.value)
        } finally { controller.destroy() }
    }

    @Test fun `a closed host gate clears a pending sweep so unrelated gateway passes stop waking the host`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        shadowOf(ApplicationProvider.getApplicationContext<Application>()).denyPermissions(Manifest.permission.READ_SMS)
        val controller = createService()
        val service = controller.get()
        GoogleMessagesLinkService.registerSendWake()
        GoogleMessagesLinkService.setReadSweepPendingForTest(true)
        val runMarkers = GoogleMessagesLinkService::class.java.getDeclaredMethod("runReadMarkers").apply { isAccessible = true }
        GoogleMessagesLinkService::class.java.getDeclaredField("readMarkerWork").apply { isAccessible = true }.set(
            service,
            RcsNativeSendWork(
                enabled = { true }, candidates = { listOf(RcsNativeCommand("sweep", "", "")) },
                execute = { runMarkers.invoke(service) }, current = { true }, executor = Executor(Runnable::run),
            ),
        )
        try {
            assertTrue(RcsReadWake.sweepPending())
            GoogleMessagesLinkService.onReadMarkersEvent()
            assertFalse(RcsReadWake.sweepPending())
        } finally {
            GoogleMessagesLinkService.setReadSweepPendingForTest(false)
            controller.destroy()
        }
    }

    @Test fun `read markers, connection ready, and connection recovered each request one marker run, and read markers starts no other work`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        val calls = mutableListOf<String>()
        for (field in listOf("readMarkerWork", "readWork", "nativeRcsSendWork", "mediaRcsSendWork")) {
            val work = RcsNativeSendWork(
                enabled = { true }, candidates = { calls += field; emptyList() },
                execute = {}, current = { true }, executor = Executor(Runnable::run),
            )
            GoogleMessagesLinkService::class.java.getDeclaredField(field).apply { isAccessible = true }.set(controller.get(), work)
        }
        try {
            GoogleMessagesLinkService.onReadMarkersEvent()
            assertEquals(listOf("readMarkerWork"), calls)
            calls.clear()
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            assertEquals(1, calls.count { it == "readMarkerWork" })
            calls.clear()
            GoogleMessagesLinkService.onLinkEvent("conn", "recovered")
            assertEquals(1, calls.count { it == "readMarkerWork" })
        } finally { controller.destroy() }
    }

    @Test fun `the release wake starts text and media send work once each, and never receive or member discovery`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        val calls = mutableListOf<String>()
        for (field in listOf("nativeRcsSendWork", "mediaRcsSendWork", "mediaRcsReceiveWork", "reactionWork", "groupMemberChangeWork", "groupNameChangeWork")) {
            val work = RcsNativeSendWork(
                enabled = { true }, candidates = { calls += field; emptyList() },
                execute = {}, current = { true }, executor = Executor(Runnable::run),
            )
            GoogleMessagesLinkService::class.java.getDeclaredField(field).apply { isAccessible = true }.set(controller.get(), work)
        }
        try {
            GoogleMessagesLinkService.registerSendWake()
            // The release and not-done wake is wakeNativeRcsSends, which is this listener call with no progress.
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = false)
            assertEquals(1, calls.count { it == "nativeRcsSendWork" })
            assertEquals(1, calls.count { it == "mediaRcsSendWork" })
            assertEquals(0, calls.count { it == "mediaRcsReceiveWork" })
            assertEquals(0, calls.count { it == "groupMemberChangeWork" })
            assertEquals(0, calls.count { it == "reactionWork" })
            assertEquals(0, calls.count { it == "groupNameChangeWork" })
        } finally { controller.destroy() }
    }

    @Test fun `group member capability is published from the notification executor, never true before this run's index read, and a repeated ready publishes to core but wakes once`() {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
        }
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            notifications.runAll()
            assertFalse("no true before this run's index read", published.contains(true))
            val wakesBeforeReady = wakes

            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            assertFalse("true waits for the notification executor", published.contains(true))
            notifications.runAll()
            assertEquals(true, published.last())
            assertEquals(wakesBeforeReady + 1, wakes)

            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            assertEquals("core dedups; Kotlin wakes only on an edge", true, published.last())
            assertEquals(wakesBeforeReady + 1, wakes)

            handle.status = NEEDS_RELINK_STATUS
            handle.allowRunReturn.countDown()
            awaitWorkerExit(controller.get())
            controller.destroy()
            notifications.runAll()
            assertEquals(false, published.last())
            assertEquals(wakesBeforeReady + 2, wakes)
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `a retried run on the same handle publishes no true until its own index read`() {
        val handle = object : MutableStatusRunHandle() {
            var runs = 0
            val secondRunEntered = CountDownLatch(1)
            val firstRunMayFail = CountDownLatch(1)
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun run() {
                runs += 1
                if (runs == 1) {
                    runEntered.countDown()
                    firstRunMayFail.await()
                    throw Exception("synthetic_retry")
                }
                secondRunEntered.countDown()
                allowRunReturn.await()
            }
        }
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        val published = mutableListOf<Boolean>()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            sleeper = {},
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            assertEquals(true, published.last())

            handle.firstRunMayFail.countDown()
            awaitRunEntered(handle.secondRunEntered, "handle.secondRunEntered")
            notifications.runAll()
            assertEquals("the second run starts without a fresh index read", false, published.last())

            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            assertEquals(true, published.last())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `a readiness pass from a previous run cannot advertise support for the run that followed on the same handle`() {
        val handle = SnapshotLatchHandle()
        val notifications = QueueExecutor()
        val bootstrap = java.util.concurrent.Executors.newSingleThreadExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            sleeper = {},
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            // Run 1's readiness reads its index and then blocks before it records support.
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            assertTrue(handle.snapshotEntered.await(1, TimeUnit.SECONDS))

            // Run 1 ends; run 2 starts on the same handle and clears the run-1 readiness.
            handle.firstRunMayFail.countDown()
            awaitRunEntered(handle.secondRunEntered, "handle.secondRunEntered")

            // The stale pass finishes now; the single bootstrap thread lets the wait below see it complete.
            handle.releaseSnapshot.countDown()
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)
            notifications.runAll()
            assertFalse("run 1's readiness must not advertise for run 2", published.contains(true))

            val wakesBeforeRunTwoReady = wakes
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)
            notifications.runAll()
            assertEquals(true, published.last())
            assertEquals(wakesBeforeRunTwoReady + 1, wakes)
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
            bootstrap.shutdownNow()
        }
    }

    @Test fun `a queued publish from a finished run cannot report support during retry backoff, and the next run proves its own readiness`() {
        val handle = object : MutableStatusRunHandle() {
            var runs = 0
            val secondRunEntered = CountDownLatch(1)
            val firstRunMayFail = CountDownLatch(1)
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun run() {
                runs += 1
                if (runs == 1) {
                    runEntered.countDown()
                    firstRunMayFail.await()
                    throw Exception("synthetic_retry")
                }
                secondRunEntered.countDown()
                allowRunReturn.await()
            }
        }
        val backoffEntered = CountDownLatch(1)
        val releaseBackoff = CountDownLatch(1)
        val notifications = QueueExecutor()
        val bootstrap = java.util.concurrent.Executors.newSingleThreadExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            sleeper = { backoffEntered.countDown(); releaseBackoff.await() },
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            // Run 1's readiness has recorded its proof; the publish it queued is not drained yet.
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)

            handle.firstRunMayFail.countDown()
            assertTrue("run 1 reached retry backoff", backoffEntered.await(5, TimeUnit.SECONDS))
            notifications.runAll()
            assertFalse("a publish queued by run 1 must not report support during backoff", published.contains(true))
            assertEquals(false, published.last())
            val wakesDuringBackoff = wakes

            releaseBackoff.countDown()
            assertTrue(handle.secondRunEntered.await(5, TimeUnit.SECONDS))
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)
            notifications.runAll()
            assertEquals(true, published.last())
            assertEquals(wakesDuringBackoff + 1, wakes)
        } finally {
            releaseBackoff.countDown()
            handle.allowRunReturn.countDown()
            controller.destroy()
            bootstrap.shutdownNow()
        }
    }

    @Test fun `a readiness publish queued by a finished run publishes nothing, and the next run's own proof publishes one true`() {
        val handle = object : MutableStatusRunHandle() {
            var runs = 0
            val secondRunEntered = CountDownLatch(1)
            val firstRunMayFail = CountDownLatch(1)
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun run() {
                runs += 1
                if (runs == 1) {
                    runEntered.countDown()
                    firstRunMayFail.await()
                    throw Exception("synthetic_retry")
                }
                secondRunEntered.countDown()
                allowRunReturn.await()
            }
        }
        val notifications = QueueExecutor()
        val bootstrap = java.util.concurrent.Executors.newSingleThreadExecutor()
        val published = mutableListOf<Boolean>()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            sleeper = {},
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            // Run 1 proves readiness; its publish task is queued and deliberately not drained. The targeted trigger
            // schedules readiness without a status publish, so every entry in the queue is either a readiness task
            // or one of the run's own status publishes.
            GoogleMessagesLinkService.requestTargetedRcsBootstrap("conversation")
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)

            handle.firstRunMayFail.countDown()
            assertTrue(handle.secondRunEntered.await(5, TimeUnit.SECONDS))
            // Run 2 proves its own readiness; its task queues behind run 1's.
            GoogleMessagesLinkService.requestTargetedRcsBootstrap("conversation")
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)

            notifications.runAll()
            // Only run 2's own readiness task reports support: exactly one true, and it is the last publish.
            assertEquals("published=$published", 1, published.count { it })
            assertEquals(true, published.last())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
            bootstrap.shutdownNow()
        }
    }

    @Test fun `a status sampled during a run that ended cannot publish support under the next run's proof`() {
        val handle = object : MutableStatusRunHandle() {
            var runs = 0
            val sampleEntered = CountDownLatch(1)
            val releaseSample = CountDownLatch(1)
            val blockNextSample = AtomicBoolean(false)
            val secondRunEntered = CountDownLatch(1)
            val firstRunMayFail = CountDownLatch(1)
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun status(): String {
                // Only the notification thread's sample blocks, so readiness's own status reads are not held here.
                if (Thread.currentThread().name == NOTIFY_THREAD && blockNextSample.getAndSet(false)) {
                    sampleEntered.countDown()
                    releaseSample.await()
                }
                return status
            }
            override fun run() {
                runs += 1
                if (runs == 1) {
                    runEntered.countDown()
                    firstRunMayFail.await()
                    throw Exception("synthetic_retry")
                }
                secondRunEntered.countDown()
                allowRunReturn.await()
            }
        }
        val notifications = java.util.concurrent.Executors.newSingleThreadExecutor { Thread(it, NOTIFY_THREAD) }
        val bootstrap = java.util.concurrent.Executors.newSingleThreadExecutor()
        val published = java.util.Collections.synchronizedList(mutableListOf<Boolean>())
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            sleeper = {},
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            // The status callback samples run 1's READY status on the notification thread, and blocks there.
            handle.blockNextSample.set(true)
            GoogleMessagesLinkService.onLinkEvent("link", "probe")
            assertTrue(handle.sampleEntered.await(5, TimeUnit.SECONDS))

            // Run 1 ends; run 2 starts while the sample is still held.
            handle.firstRunMayFail.countDown()
            assertTrue(handle.secondRunEntered.await(5, TimeUnit.SECONDS))

            // Queue order behind the held sample: run 1's end, run 2's start, this barrier, then run 2's own readiness.
            val barrierReached = CountDownLatch(1)
            val releaseBarrier = CountDownLatch(1)
            notifications.execute {
                barrierReached.countDown()
                releaseBarrier.await()
            }
            GoogleMessagesLinkService.requestTargetedRcsBootstrap("conversation")
            bootstrap.submit {}.get(5, TimeUnit.SECONDS)

            val beforeRelease = published.size
            handle.releaseSample.countDown()
            assertTrue(barrierReached.await(5, TimeUnit.SECONDS))
            // Everything queued before the barrier has run: the stale sample, run 1's end (false), run 2's start (false).
            // The stale sample must add no group-member publish, so only those two falses may appear.
            assertEquals(
                "the stale sample published group-member support: published=$published",
                listOf(false, false),
                published.subList(beforeRelease, published.size).toList(),
            )

            releaseBarrier.countDown()
            notifications.submit {}.get(5, TimeUnit.SECONDS)
            // Run 2's own readiness publishes its single true, last.
            assertEquals(listOf(false, false, true), published.subList(beforeRelease, published.size).toList())
        } finally {
            handle.releaseSample.countDown()
            handle.allowRunReturn.countDown()
            controller.destroy()
            bootstrap.shutdownNow()
            notifications.shutdownNow()
        }
    }

    @Test fun `a fresh process withdraws a group-member capability that a previous process left true, exactly once`() {
        GoogleMessagesLinkService.resetGroupMemberSupportForTest()
        val handle = MutableStatusRunHandle()
        val notifications = QueueExecutor()
        val published = java.util.Collections.synchronizedList(mutableListOf<Boolean>())
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            // Teardown runs while this process's start-up publishes are still queued; the queued ones are discarded.
            controller.destroy()
            handle.allowRunReturn.countDown()
            assertTrue(controller.get().joinWorker())
            notifications.runAll()
            assertEquals("teardown withdraws the value a previous process may have persisted", listOf(false), published)
        } finally {
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `a fresh process withdraws a reaction capability that a previous process left true, exactly once`() {
        GoogleMessagesLinkService.resetReactionSupportForTest()
        val handle = MutableStatusRunHandle()
        val notifications = QueueExecutor()
        val published = java.util.Collections.synchronizedList(mutableListOf<Boolean>())
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            controller.destroy()
            handle.allowRunReturn.countDown()
            assertTrue(controller.get().joinWorker())
            notifications.runAll()
            assertEquals("teardown withdraws the value a previous process may have persisted", listOf(false), published)
        } finally {
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `a process that already published false does not publish again on teardown`() {
        GoogleMessagesLinkService.resetGroupMemberSupportForTest()
        val handle = MutableStatusRunHandle()
        val notifications = QueueExecutor()
        val published = java.util.Collections.synchronizedList(mutableListOf<Boolean>())
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            publishGroupMemberChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupMemberChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            notifications.runAll()
            assertEquals(false, published.last())
            val beforeTeardown = published.toList()
            controller.destroy()
            handle.allowRunReturn.countDown()
            assertTrue(controller.get().joinWorker())
            notifications.runAll()
            assertEquals("a known false is not sent again at teardown", beforeTeardown, published.toList())
        } finally {
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `blocked send retry callback records timer wake`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        val records = mutableListOf<String>()
        try {
            val retry = GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry")
                .apply { isAccessible = true }.get(controller.get())
            @Suppress("UNCHECKED_CAST")
            val callback = BlockedSendRetry::class.java.getDeclaredField("retry")
                .apply { isAccessible = true }.get(retry) as () -> Unit
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) { callback() }
            assertTrue(records.any { it.endsWith("29=363") })
        } finally {
            controller.destroy()
        }
    }
    @Before
    fun setUp() {
        if (!unenrolled) enrollAndUnlock()
    }

    @After
    fun cleanUp() {
        // A failed test can leave its service active; destroy it before the bridge executors shut down below, so the
        // next test's service never meets a terminated executor.
        serviceControllers.forEach { runCatching { it.destroy() } }
        GoogleMessagesLinkService.stopActiveWorker()
        LinkRuntime.resetForTest()
        LinkCoreBridge.resetForTest()
        LinkTestDeps.service = null
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = null
        RemoteMessagingRuntime.peersListener = null
        awaitQueuedLinkWork()
        GoogleMessagesLinkService.resetReactionSupportForTest()
        GoogleMessagesLinkService.resetReactionUploadLatchForTest()
        // The last-published cache is process-wide; without this reset a earlier test's false hides a later teardown.
        GoogleMessagesLinkService.resetGroupMemberSupportForTest()
        GoogleMessagesLinkService.resetGroupNameChangeSupportForTest()
    }

    /**
     * Waits for the work a test leaves queued on the link's executors. Robolectric gives the next test a new
     * Application but keeps this sandbox's [NativeGateway], so a queued task that opened the gateway after the next
     * test's reset would reopen it for this test's Application, and the next enrollment would refuse to import.
     * Every wait is attempted even after one fails; the first failure is rethrown with the rest suppressed.
     * Runs before [GatewayTestBase.closeOwner].
     */
    private fun awaitQueuedLinkWork() {
        val failures = mutableListOf<Throwable>()
        fun attempt(step: () -> Unit) { runCatching(step).exceptionOrNull()?.let(failures::add) }
        // Workers hand work to the executors below, so they must exit first.
        serviceControllers.forEach { attempt { assertTrue("service worker did not exit", it.get().joinWorker()) } }
        // Each executor is a single thread, so a task queued now runs after every earlier one.
        attempt { linkExecutors().forEach { executor -> attempt { executor.submit {}.get(5, TimeUnit.SECONDS) } } }
        typingBridgeExecutors.forEach(ExecutorService::shutdown)
        typingBridgeExecutors.forEach { attempt { assertTrue("typing bridge did not drain", it.awaitTermination(5, TimeUnit.SECONDS)) } }
        failures.firstOrNull()?.let { first -> failures.drop(1).forEach(first::addSuppressed); throw first }
    }

    /**
     * The link's shared executors, each listed before the ones its tasks queue work on: engine callbacks feed the
     * other queues, readiness and receive sweeps start the send queues, and sends queue media transfers. Work a task
     * waits for, such as a notification task's lifecycle record, finishes inside that task's own barrier. A finished
     * media transfer restarts sends, but this class queues no media. Three of these are private, so they are read
     * reflectively.
     */
    private fun linkExecutors(): List<ExecutorService> = listOf(
        LinkRuntime.callbackExecutor,
        DEFAULT_RCS_BOOTSTRAP_EXECUTOR,
        DEFAULT_RCS_RECEIVE_EXECUTOR,
        privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR"),
        privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_MEDIA_EXECUTOR"),
        DEFAULT_RCS_ELIGIBILITY_EXECUTOR,
        privateExecutor(LinkCoreBridge::class.java, LinkCoreBridge, "lifecycleExecutor"),
        DEFAULT_NOTIFICATION_EXECUTOR,
        DEFAULT_CLOSE_EXECUTOR,
        DEFAULT_TYPING_EXECUTOR,
    )

    private fun privateExecutor(owner: Class<*>, instance: Any?, name: String): ExecutorService =
        owner.getDeclaredField(name).apply { isAccessible = true }.get(instance) as ExecutorService


    @Test fun `restart sweep does not run before ready`() {
        val handle = BlockingRunHandle()
        val executor = QueueExecutor()
        val sweeps = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            receiveSweepExecutor = executor,
            receiveSweep = { _, _ -> sweeps.incrementAndGet() },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        executor.runAll()

        assertEquals(0, sweeps.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `reactions are supported only while native RCS is on and the link is linked and running`() {
        val linked = LinkStatus(1, "linked", true, true, true, 0, "")
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = null
        assertTrue(GoogleMessagesLinkService.reactionsSupported(linked))
        assertFalse(GoogleMessagesLinkService.reactionsSupported(linked.copy(running = false)))
        assertFalse(GoogleMessagesLinkService.reactionsSupported(linked.copy(state = "needs_relink")))

        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = false
        assertFalse(GoogleMessagesLinkService.reactionsSupported(linked))
    }

    @Test fun `service startup settles interrupted group rename attempts even while the link is offline`() {
        installEngine(StatusHandle(UNLINKED_STATUS))
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        val settled = CountDownLatch(1)
        val settlements = AtomicInteger()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            groupNameChangeCore = { _ ->
                object : RcsGroupNameChangeCore {
                    override fun settleInterrupted() {
                        settlements.incrementAndGet()
                        settled.countDown()
                    }
                    override fun pendingJobs(): List<NativeGroupNameChangeJob> = emptyList()
                    override fun begin(requestId: String): NativeGroupNameChangeAttemptDecision = NativeGroupNameChangeAttemptDecision.NotPending
                    override fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?) = Unit
                }
            },
        )
        val controller = startService()
        try {
            assertTrue("startup settlement ran without a link lease", settled.await(5, TimeUnit.SECONDS))
            assertTrue(settlements.get() >= 1)
        } finally {
            controller.destroy()
        }
    }

    @Test fun `startup settlement is not cancelled when the service is destroyed before the send executor reaches it`() {
        val blockerStarted = CountDownLatch(1)
        val releaseBlocker = CountDownLatch(1)
        privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR").execute {
            blockerStarted.countDown()
            releaseBlocker.await(5, TimeUnit.SECONDS)
        }
        assertTrue(blockerStarted.await(5, TimeUnit.SECONDS))
        installEngine(StatusHandle(UNLINKED_STATUS))
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        val core = FakeGroupNameCore()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(groupNameChangeCore = { _ -> core })
        val controller = startService()
        controller.destroy()
        releaseBlocker.countDown()
        assertTrue("startup settlement still runs after teardown", core.settled.await(5, TimeUnit.SECONDS))
    }

    @Test fun `a reaction listed after readiness runs on the native-progress wake without any later link callback and requests a result upload`() {
        val prepared = AtomicInteger()
        val committed = AtomicInteger()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun ownerGeneration(): Long = 1L
            override fun prepareReaction(requestJson: String): String {
                prepared.incrementAndGet()
                return "{\"code\":\"prepared\"}"
            }
            override fun commitPreparedReaction(requestJson: String): String {
                committed.incrementAndGet()
                return "{\"code\":\"accepted\"}"
            }
        }
        val bootstrap = QueueExecutor()
        val notifications = QueueExecutor()
        val pending = AtomicBoolean(false)
        val outcomes = mutableListOf<NativeReactionOutcome>()
        val core = object : RcsReactionCore {
            override fun pendingJobsReport() = NativeReactionJobsReport(if (pending.get()) listOf(NativeReactionJob("r", "m", "c", "👍")) else emptyList(), 0u)
            override fun begin(requestId: String) = NativeReactionAttemptDecision(
                true, requestId, "g-c", "g-m", NativeReactionAction.ADD, "👍", null,
            )
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) {
                outcomes.add(outcome)
                pending.set(false)
            }
        }
        val uploads = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications, bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run), receiveSweep = { _, _ -> },
            reactionCore = { _ -> core }, wakeGatewayForReactionResult = { uploads.incrementAndGet() },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            val sendExecutor = privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR")
            sendExecutor.submit {}.get(5, TimeUnit.SECONDS)
            val recoveryUploads = uploads.get()
            pending.set(true)
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            sendExecutor.submit {}.get(5, TimeUnit.SECONDS)
            assertEquals(1, prepared.get())
            assertEquals(1, committed.get())
            assertEquals(listOf(NativeReactionOutcome.SENT), outcomes)
            assertEquals(recoveryUploads + 1, uploads.get())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `empty reaction discovery uploads once across progress wakes`() {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
        }
        val bootstrap = QueueExecutor()
        val notifications = QueueExecutor()
        val uploads = AtomicInteger()
        val core = object : RcsReactionCore {
            override fun pendingJobsReport() = NativeReactionJobsReport(emptyList(), 0u)
            override fun begin(requestId: String): NativeReactionAttemptDecision = error("unexpected begin")
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) = Unit
        }
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications, bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run), receiveSweep = { _, _ -> },
            reactionCore = { _ -> core }, wakeGatewayForReactionResult = { uploads.incrementAndGet() },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            val executor = privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR")
            executor.submit {}.get(5, TimeUnit.SECONDS)
            assertEquals(1, uploads.get())
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            executor.submit {}.get(5, TimeUnit.SECONDS)
            assertEquals(1, uploads.get())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `settlements discovered on progress wake upload even after recovery`() {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
        }
        val bootstrap = QueueExecutor()
        val notifications = QueueExecutor()
        val uploads = AtomicInteger()
        val mode = AtomicInteger()
        val discoveries = AtomicInteger()
        val core = object : RcsReactionCore {
            override fun pendingJobsReport(): NativeReactionJobsReport = when (mode.get()) {
                1 -> NativeReactionJobsReport(emptyList(), 1u)
                2 -> NativeReactionJobsReport(listOf(NativeReactionJob("r", "m", "c", "👍")), if (discoveries.getAndIncrement() == 0) 1u else 0u)
                else -> NativeReactionJobsReport(emptyList(), 0u)
            }
            override fun begin(requestId: String) = NativeReactionAttemptDecision(false, null, null, null, null, null, NativeReactionRefusal.BUSY)
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) = Unit
        }
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications, bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run), receiveSweep = { _, _ -> },
            reactionCore = { _ -> core }, wakeGatewayForReactionResult = { uploads.incrementAndGet() },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            val executor = privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR")
            executor.submit {}.get(5, TimeUnit.SECONDS)
            assertEquals(1, uploads.get())
            GoogleMessagesLinkService.registerSendWake()
            fun wake() {
                dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
                executor.submit {}.get(5, TimeUnit.SECONDS)
            }
            wake()
            assertEquals(1, uploads.get())
            mode.set(1)
            wake()
            assertEquals(2, uploads.get())
            mode.set(0)
            wake()
            assertEquals(2, uploads.get())
            mode.set(2)
            wake()
            assertEquals(3, uploads.get())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `destroyed service does not claim recovery after paused discovery`() {
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val uploads = AtomicInteger()
        val paused = AtomicBoolean(true)
        val destroying = AtomicBoolean(false)
        val releasedDuringDestroy = AtomicBoolean(false)
        val executor = privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR")
        val core = object : RcsReactionCore {
            override fun pendingJobsReport(): NativeReactionJobsReport {
                if (paused.get()) {
                    entered.countDown()
                    release.await(5, TimeUnit.SECONDS)
                }
                return NativeReactionJobsReport(emptyList(), 0u)
            }
            override fun begin(requestId: String): NativeReactionAttemptDecision = error("unexpected begin")
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) = Unit
        }
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            receiveSweepExecutor = Executor(Runnable::run), receiveSweep = { _, _ -> },
            reactionCore = { _ -> core }, wakeGatewayForReactionResult = { uploads.incrementAndGet() },
            typingExecutor = QueueExecutor(),
            typingBridgeFactory = { app -> TypingBridge(context = app, executor = Executor { task ->
                if (destroying.get() && releasedDuringDestroy.compareAndSet(false, true)) {
                    paused.set(false)
                    release.countDown()
                    executor.submit {}.get(5, TimeUnit.SECONDS)
                }
                task.run()
            }) },
        )
        val first = MutableStatusRunHandle()
        installEngine(first)
        val controller1 = startService()
        try {
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            destroying.set(true)
            controller1.destroy()
            assertTrue(releasedDuringDestroy.get())
            assertEquals(0, uploads.get())
            val second = MutableStatusRunHandle()
            installEngine(second)
            val controller2 = startService()
            try {
                executor.submit {}.get(5, TimeUnit.SECONDS)
                assertEquals(1, uploads.get())
            } finally {
                second.allowRunReturn.countDown()
                controller2.destroy()
            }
        } finally {
            release.countDown()
            first.allowRunReturn.countDown()
        }
    }

    @Test fun `commit waiting for native lock during teardown skips Go commit and records link unavailable`() {
        reactionWaitingForNativeLockDuringDestroy(commit = true)
    }

    @Test fun `prepare waiting for native lock during teardown skips Go prepare and records link unavailable`() {
        reactionWaitingForNativeLockDuringDestroy(commit = false)
    }

    private fun reactionWaitingForNativeLockDuringDestroy(commit: Boolean) {
        val lockHeld = CountDownLatch(1)
        val releaseLock = CountDownLatch(1)
        val enteringCall = CountDownLatch(1)
        val destroying = AtomicBoolean(false)
        val releasedDuringDestroy = AtomicBoolean(false)
        val prepared = AtomicInteger()
        val committed = AtomicInteger()
        val uploads = AtomicInteger()
        val outcomes = mutableListOf<Pair<NativeReactionOutcome, NativeReactionRefusal?>>()
        var drainThread = Thread()
        var lockHolder: Thread? = null
        val handle = object : MutableStatusRunHandle() {
            override fun ownerGeneration() = 1L
            override fun prepareReaction(requestJson: String): String {
                prepared.incrementAndGet()
                return "{\"code\":\"prepared\"}"
            }
            override fun commitPreparedReaction(requestJson: String): String {
                committed.incrementAndGet()
                return "{\"code\":\"accepted\"}"
            }
        }
        val core = object : RcsReactionCore {
            override fun pendingJobsReport() = NativeReactionJobsReport(listOf(NativeReactionJob("r", "m", "c", "👍")), 0u)
            override fun begin(requestId: String) = NativeReactionAttemptDecision(
                true, requestId, "g-c", "g-m", NativeReactionAction.ADD, "👍", null,
            )
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) {
                outcomes.add(outcome to reason)
            }
        }
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            reactionCore = { _ -> null },
            typingExecutor = QueueExecutor(),
            typingBridgeFactory = { app -> TypingBridge(context = app, executor = Executor { task ->
                if (destroying.get() && releasedDuringDestroy.compareAndSet(false, true)) {
                    releaseLock.countDown()
                    drainThread.join(5_000)
                }
                task.run()
            }) },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            val service = controller.get()
            val lease = requireNotNull(LinkRuntime.handleLease(service))
            val shouldContinue = { service.isLifecycleCurrentForTest() }
            val adapter = RcsReactionGoAdapter(lease, shouldContinue)
            fun holdLock() {
                lockHolder = Thread {
                    LinkRuntime.withCapturedLinkOperation(lease) {
                        lockHeld.countDown()
                        releaseLock.await(5, TimeUnit.SECONDS)
                    }
                }.apply { isDaemon = true; start() }
                check(lockHeld.await(5, TimeUnit.SECONDS))
            }
            val go = object : RcsReactionGo {
                override fun ownerGeneration(): Long {
                    val generation = adapter.ownerGeneration()
                    if (!commit) holdLock()
                    return generation
                }
                override fun isCurrent() = adapter.isCurrent()
                override fun prepare(requestJson: String): String? {
                    if (!commit) enteringCall.countDown()
                    val result = adapter.prepare(requestJson)
                    if (commit) holdLock()
                    return result
                }
                override fun commit(requestJson: String): String? {
                    enteringCall.countDown()
                    return adapter.commit(requestJson)
                }
            }
            drainThread = Thread {
                RcsReactionCoordinator(go, core, { uploads.incrementAndGet() }, ReactionUploadLatch().apply { claim() }, shouldContinue = shouldContinue).drain()
            }.apply { isDaemon = true; start() }
            assertTrue(enteringCall.await(5, TimeUnit.SECONDS))
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
            while (drainThread.state != Thread.State.BLOCKED && System.nanoTime() < deadline) {
                java.util.concurrent.locks.LockSupport.parkNanos(1_000_000L)
            }
            assertEquals(Thread.State.BLOCKED, drainThread.state)
            destroying.set(true)
            controller.destroy()
            assertTrue(releasedDuringDestroy.get())
            assertTrue(!drainThread.isAlive)
            assertEquals(if (commit) 1 else 0, prepared.get())
            assertEquals(0, committed.get())
            assertEquals(listOf(NativeReactionOutcome.NOT_SENT to NativeReactionRefusal.LINK_UNAVAILABLE), outcomes)
            assertEquals(1, uploads.get())
        } finally {
            releaseLock.countDown()
            handle.allowRunReturn.countDown()
            lockHolder?.join(5_000)
            drainThread.join(5_000)
        }
    }

    @Test fun `destroy during prepare records not sent and uploads`() {
        reactionReleasedDuringDestroy(commitInFlight = false)
    }

    @Test fun `destroy during commit records sent and uploads`() {
        reactionReleasedDuringDestroy(commitInFlight = true)
    }

    private fun reactionReleasedDuringDestroy(commitInFlight: Boolean) {
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val destroying = AtomicBoolean(false)
        val releasedDuringDestroy = AtomicBoolean(false)
        val committed = AtomicInteger()
        val uploads = AtomicInteger()
        val pending = AtomicBoolean(false)
        val outcomes = mutableListOf<Pair<NativeReactionOutcome, NativeReactionRefusal?>>()
        val sendExecutor = privateExecutor(GoogleMessagesLinkService::class.java, null, "NATIVE_RCS_SEND_EXECUTOR")
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun ownerGeneration(): Long = 1L
            override fun prepareReaction(requestJson: String): String {
                if (!commitInFlight) {
                    entered.countDown()
                    release.await(5, TimeUnit.SECONDS)
                }
                return "{\"code\":\"prepared\"}"
            }
            override fun commitPreparedReaction(requestJson: String): String {
                if (commitInFlight) {
                    entered.countDown()
                    release.await(5, TimeUnit.SECONDS)
                }
                committed.incrementAndGet()
                return "{\"code\":\"accepted\"}"
            }
        }
        val core = object : RcsReactionCore {
            override fun pendingJobsReport() = NativeReactionJobsReport(
                if (pending.get()) listOf(NativeReactionJob("r", "m", "c", "👍")) else emptyList(), 0u,
            )
            override fun begin(requestId: String) = NativeReactionAttemptDecision(
                true, requestId, "g-c", "g-m", NativeReactionAction.ADD, "👍", null,
            )
            override fun recordOutcome(requestId: String, outcome: NativeReactionOutcome, reason: NativeReactionRefusal?) {
                outcomes.add(outcome to reason)
                pending.set(false)
            }
        }
        val bootstrap = QueueExecutor()
        val notifications = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications, bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run), receiveSweep = { _, _ -> },
            reactionCore = { _ -> core }, wakeGatewayForReactionResult = { uploads.incrementAndGet() },
            typingExecutor = QueueExecutor(),
            typingBridgeFactory = { app -> TypingBridge(context = app, executor = Executor { task ->
                if (destroying.get() && releasedDuringDestroy.compareAndSet(false, true)) {
                    release.countDown()
                    sendExecutor.submit {}.get(5, TimeUnit.SECONDS)
                }
                task.run()
            }) },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            sendExecutor.submit {}.get(5, TimeUnit.SECONDS)
            val recoveryUploads = uploads.get()
            pending.set(true)
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            destroying.set(true)
            controller.destroy()
            assertTrue(releasedDuringDestroy.get())
            assertEquals(if (commitInFlight) 1 else 0, committed.get())
            assertEquals(
                if (commitInFlight) listOf(NativeReactionOutcome.SENT to null)
                else listOf(NativeReactionOutcome.NOT_SENT to NativeReactionRefusal.LINK_UNAVAILABLE),
                outcomes,
            )
            assertEquals(recoveryUploads + 1, uploads.get())
        } finally {
            release.countDown()
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `a rename listed after readiness runs on the native-progress wake without any later link callback`() {
        val prepared = AtomicInteger()
        val committed = AtomicInteger()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
            override fun ownerGeneration(): Long = 1L
            override fun prepareGroupRename(requestJson: String): String {
                prepared.incrementAndGet()
                return "{\"code\":\"prepared\"}"
            }
            override fun commitPreparedGroupRename(requestJson: String): String {
                committed.incrementAndGet()
                return "{\"code\":\"done\"}"
            }
        }
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        val core = FakeGroupNameCore()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            groupNameChangeCore = { _ -> core },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            // The rename is listed only now; no link callback follows, so only the progress wake can start it.
            core.pending = listOf(NativeGroupNameChangeJob("request-1", "conversation-1", "g-1", "New name"))
            GoogleMessagesLinkService.registerSendWake()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)

            assertTrue("rename outcome recorded", core.recorded.await(5, TimeUnit.SECONDS))
            assertEquals(1, prepared.get())
            assertEquals(1, committed.get())
            assertEquals(listOf("request-1" to NativeGroupNameChangeOutcome.DONE), core.outcomes)
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `group rename capability is published true after this run's index read and withdrawn on terminal teardown`() {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"
        }
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        val published = mutableListOf<Boolean>()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = notifications,
            bootstrapExecutor = bootstrap,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
            publishGroupNameChangeCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForGroupNameChangeCapability = {},
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            notifications.runAll()
            assertFalse("no true before this run's index read", published.contains(true))

            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            bootstrap.runAll()
            notifications.runAll()
            assertEquals(true, published.last())

            handle.status = NEEDS_RELINK_STATUS
            handle.allowRunReturn.countDown()
            awaitWorkerExit(controller.get())
            controller.destroy()
            notifications.runAll()
            assertEquals("terminal teardown withdraws the capability", false, published.last())
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test fun `group rename shares the member-change gate and needs the real engine, this run's proof, and a linked running link`() {
        val linked = LinkStatus(1, "linked", true, true, true, 0, "")
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = null
        assertTrue(GoogleMessagesLinkService.groupNameChangesSupported(linked, realEngine = true, ready = true))
        assertFalse(GoogleMessagesLinkService.groupNameChangesSupported(linked, realEngine = true, ready = false))
        assertFalse(GoogleMessagesLinkService.groupNameChangesSupported(linked, realEngine = false, ready = true))
        assertFalse(GoogleMessagesLinkService.groupNameChangesSupported(linked.copy(running = false), realEngine = true, ready = true))
        assertFalse(GoogleMessagesLinkService.groupNameChangesSupported(linked.copy(state = "needs_relink"), realEngine = true, ready = true))

        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = false
        assertFalse(GoogleMessagesLinkService.groupNameChangesSupported(linked, realEngine = true, ready = true))
    }

    @Test fun `group member changes are advertised only on the real engine, after an index read on this run, while linked and running`() {
        val linked = LinkStatus(1, "linked", true, true, true, 0, "")
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = null
        assertTrue(GoogleMessagesLinkService.groupMemberChangesSupported(linked, realEngine = true, ready = true))
        assertFalse(GoogleMessagesLinkService.groupMemberChangesSupported(linked, realEngine = true, ready = false))
        assertFalse(GoogleMessagesLinkService.groupMemberChangesSupported(linked, realEngine = false, ready = true))
        assertFalse(GoogleMessagesLinkService.groupMemberChangesSupported(linked.copy(running = false), realEngine = true, ready = true))
        assertFalse(GoogleMessagesLinkService.groupMemberChangesSupported(linked.copy(state = "needs_relink"), realEngine = true, ready = true))

        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = false
        assertFalse(GoogleMessagesLinkService.groupMemberChangesSupported(linked, realEngine = true, ready = true))
    }

    @Test fun `native RCS gate defaults on and honors the test override`() {
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = null
        assertTrue(GoogleMessagesLinkService.nativeRcsEnabled())

        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = false
        assertFalse(GoogleMessagesLinkService.nativeRcsEnabled())
    }

    @Test fun `restart sweep fetches once and closes an empty gap without a completion write`() {
        val handle = ReadyGapHandle()
        val core = ReadySweepCore()
        val coordinator = RcsReceiveCoordinator(
            ApplicationProvider.getApplicationContext(),
            core,
            enabled = { true },
        )
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            receiveSweepExecutor = Executor(Runnable::run),
            bootstrapExecutor = Executor(Runnable::run),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweep = { lease, cancelled -> coordinator.resume(lease.handle, cancelled) },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        assertEquals(0, handle.gapRequests.get())
        assertEquals(0, core.completions.get())

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(1, handle.gapRequests.get())
        assertEquals(0, core.completions.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `restart sweep runs again after reconnect ready`() {
        val handle = ReconnectRunHandle()
        val executor = QueueExecutor()
        val sweeps = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            sleeper = {},
            receiveSweepExecutor = executor,
            bootstrapExecutor = Executor(Runnable::run),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweep = { _, _ -> sweeps.incrementAndGet() },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.firstRunEntered, "handle.firstRunEntered")
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        handle.allowFirstRunReturn.countDown()
        awaitRunEntered(handle.secondRunEntered, "handle.secondRunEntered")
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()

        assertEquals(2, sweeps.get())
        handle.allowSecondRunReturn.countDown()
        controller.destroy()
    }

    @Test fun `stale run generation sweep is suppressed after reconnect`() {
        val handle = ReconnectRunHandle()
        val executor = QueueExecutor()
        val sweeps = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            sleeper = {},
            receiveSweepExecutor = executor,
            bootstrapExecutor = Executor(Runnable::run),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweep = { _, _ -> sweeps.incrementAndGet() },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.firstRunEntered, "handle.firstRunEntered")
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        handle.allowFirstRunReturn.countDown()
        awaitRunEntered(handle.secondRunEntered, "handle.secondRunEntered")
        executor.runAll()
        assertEquals(0, sweeps.get())

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        assertEquals(1, sweeps.get())
        handle.allowSecondRunReturn.countDown()
        controller.destroy()
    }

    @Test fun `overlapping ready wakes remain single flight and coalesce a followup`() {
        val handle = BlockingRunHandle()
        val active = AtomicInteger()
        val maximumActive = AtomicInteger()
        val sweeps = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            receiveSweepExecutor = Executor(Runnable::run),
            bootstrapExecutor = Executor(Runnable::run),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweep = { _, _ ->
                val nowActive = active.incrementAndGet()
                maximumActive.updateAndGet { maxOf(it, nowActive) }
                if (sweeps.incrementAndGet() == 1) GoogleMessagesLinkService.onLinkEvent("conn", "ready")
                active.decrementAndGet()
            },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(2, sweeps.get())
        assertEquals(1, maximumActive.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `ready event has no restart sweep effect while the native gate is off`() {
        val handle = BlockingRunHandle()
        val executor = QueueExecutor()
        val sweeps = AtomicInteger()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = false
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            receiveSweepExecutor = executor,
            receiveSweep = { _, _ -> sweeps.incrementAndGet() },
        )
        installEngine(handle)

        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()

        assertEquals(0, sweeps.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test
    fun `cancel while native run is entered closes the handle and run rejects admission`() {
        val handle = FenceHandle()
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        controller.destroy()

        assertTrue(handle.interruptObserved.await(1, TimeUnit.SECONDS))
        assertTrue(handle.closeCalled.await(1, TimeUnit.SECONDS))
        assertTrue(handle.closed)
        assertTrue(handle.runRejected.await(1, TimeUnit.SECONDS))
        assertEquals(1, handle.runCalls.get())
    }

    @Test
    fun `prestart recording cannot block main-thread service destruction or pairing admission`() {
        val handle = BlockingRunHandle()
        val recorderEntered = CountDownLatch(1)
        val releaseRecorder = CountDownLatch(1)
        val mainCallStarted = CountDownLatch(1)
        val mainCallReturned = CountDownLatch(1)
        val returnedBeforeRelease = AtomicBoolean(false)
        val blockRecorder = AtomicBoolean(false)
        LinkCoreBridge.beforeLifecycleWriteForTest = {
            if (blockRecorder.get()) {
                recorderEntered.countDown()
                check(releaseRecorder.await(10, TimeUnit.SECONDS))
            }
        }
        installEngine(handle)
        val controller = startService()
        var preStart: Thread? = null
        var destroyed = false
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            blockRecorder.set(true)
            val firstAttempt = checkNotNull(LinkRuntime.tryBeginPairing())
            val preStartThread = Thread { LinkRuntime.recordPreStart(controller.get(), firstAttempt) }.also { it.start() }
            preStart = preStartThread
            assertTrue(recorderEntered.await(1, TimeUnit.SECONDS))
            assertTrue(LinkRuntime.endPairing(firstAttempt))
            val releaseAfterObservation = Thread {
                assertTrue(mainCallStarted.await(1, TimeUnit.SECONDS))
                returnedBeforeRelease.set(mainCallReturned.await(250, TimeUnit.MILLISECONDS))
                releaseRecorder.countDown()
            }.also { it.start() }

            mainCallStarted.countDown()
            controller.destroy()
            destroyed = true
            val nextAttempt = LinkRuntime.tryBeginPairing()
            mainCallReturned.countDown()

            releaseAfterObservation.join(1_000)
            preStartThread.join(1_000)
            assertFalse(preStartThread.isAlive)
            assertEquals(NativeRcsLinkState.UNAVAILABLE, persistedLinkState())
            assertTrue("main-looper destruction and admission waited for lifecycle persistence", returnedBeforeRelease.get())
            assertTrue(nextAttempt != null)
            nextAttempt?.let { LinkRuntime.endPairing(it) }
        } finally {
            releaseRecorder.countDown()
            handle.allowRunReturn.countDown()
            if (!destroyed) controller.destroy()
            preStart?.join(1_000)
        }
    }

    @Test
    fun `old service destroy cannot close the new service handle`() {
        val oldHandle = BlockingRunHandle()
        val newHandle = BlockingRunHandle()
        installEngine(oldHandle, newHandle)
        val oldController = startService()
        awaitRunEntered(oldHandle.runEntered, "oldHandle.runEntered")

        val newController = startService()
        awaitRunEntered(newHandle.runEntered, "newHandle.runEntered")
        oldController.destroy()

        assertTrue(oldHandle.closed)
        assertFalse(newHandle.closed)
        newController.destroy()
        oldHandle.allowRunReturn.countDown()
        newHandle.allowRunReturn.countDown()
    }

    @Test
    fun `pairing wait uses monotonic clock and covers the full native budget`() {
        val handle = StatusHandle(PAIRING_STATUS)
        installEngine(handle)
        var elapsed = 0L
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            elapsedRealtime = { elapsed },
            sleeper = { elapsed += 30_000L },
        )
        val attempt = LinkRuntime.tryBeginPairing()!!

        val controller = startService()

        awaitWorkerExit(controller.get())
        assertEquals(390_000L, elapsed)
        assertTrue(LinkRuntime.endPairing(attempt))
        controller.destroy()
    }

    @Test
    fun `conn ready resets retry backoff and run refused terminates without hot loop`() {
        val handle = RetryHandle()
        installEngine(handle)
        val delays = mutableListOf<Long>()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            sleeper = { delay ->
                delays += delay
                if (delays.size == 1) GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            },
        )

        val controller = startService()

        awaitWorkerExit(controller.get())
        assertEquals(listOf(30_000L, 30_000L), delays)
        assertEquals(3, handle.runCalls.get())
        controller.destroy()
    }

    @Test
    fun `gateway wake failure does not prevent link run`() {
        val handle = MutableStatusRunHandle()
        val wakeAttempted = CountDownLatch(1)
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = Executor(Runnable::run),
            publishReactionCapability = { _, _ -> true },
            wakeGatewayForReactionCapability = {
                wakeAttempted.countDown()
                throw IllegalStateException("gateway unavailable")
            },
        )
        installEngine(handle)
        val controller = startService()
        try {
            assertTrue(wakeAttempted.await(1, TimeUnit.SECONDS))
            awaitRunEntered(handle.runEntered, "handle.runEntered")
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test
    fun `ready publishes running reaction capability without duplicate wakes`() {
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            executor.runAll()
            assertEquals(listOf(false, false), published)
            assertEquals(1, wakes)

            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            executor.runAll()
            assertEquals(listOf(false, false, true), published)
            assertEquals(2, wakes)

            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            executor.runAll()
            assertEquals(listOf(false, false, true, true), published)
            assertEquals(2, wakes)
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test
    fun `terminal teardown publishes reaction capability false after run ends before executor drains`() {
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        executor.runAll()
        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        assertEquals(true, published.last())
        val wakesBeforeTeardown = wakes
        handle.status = NEEDS_RELINK_STATUS
        handle.allowRunReturn.countDown()
        awaitWorkerExit(controller.get())
        controller.destroy()
        executor.runAll()
        assertEquals(false, published.last())
        assertEquals(wakesBeforeTeardown + 1, wakes)
    }

    @Test
    fun `replacement service that fails before publishing still withdraws previous reaction capability`() {
        val first = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = { wakes++ },
        )
        installEngine(first)
        val controller = startService()
        awaitRunEntered(first.runEntered, "first.runEntered")
        executor.runAll()
        first.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        assertEquals(true, published.last())
        val wakesBeforeTeardown = wakes
        first.allowRunReturn.countDown()
        awaitWorkerExit(controller.get())
        controller.destroy()
        val replacement = createService()
        replacement.destroy()
        executor.runAll()
        assertEquals(false, published.last())
        assertEquals(wakesBeforeTeardown + 1, wakes)
    }

    @Test
    fun `in-flight terminal capability withdrawal still wakes gateway if replaced mid-call`() {
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var wakes = 0
        var replaceOnWithdrawal = false
        var replacement: org.robolectric.android.controller.ServiceController<GoogleMessagesLinkService>? = null
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported ->
                published.add(supported)
                if (!supported && replaceOnWithdrawal) replacement = createService()
                true
            },
            wakeGatewayForReactionCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        executor.runAll()
        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        assertEquals(true, published.last())
        val wakesBeforeTeardown = wakes
        handle.allowRunReturn.countDown()
        awaitWorkerExit(controller.get())
        controller.destroy()
        replaceOnWithdrawal = true
        executor.runAll()
        assertEquals(false, published.last())
        assertEquals(wakesBeforeTeardown + 1, wakes)
        replacement?.destroy()
    }

    @Test
    fun `replacement service prevents stale terminal capability publication`() {
        val first = MutableStatusRunHandle()
        val second = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = {},
        )
        installEngine(first, second)
        val controller = startService()
        awaitRunEntered(first.runEntered, "first.runEntered")
        executor.runAll()
        first.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()
        assertEquals(true, published.last())
        first.status = NEEDS_RELINK_STATUS
        first.allowRunReturn.countDown()
        awaitWorkerExit(controller.get())
        controller.destroy()
        val replacement = createService()
        val countBeforeDrain = published.size
        executor.runAll()
        assertEquals(countBeforeDrain, published.size)
        replacement.destroy()
    }

    @Test
    fun `unavailable reaction publication does not suppress later successful wake`() {
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        var available = false
        var wakes = 0
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); available },
            wakeGatewayForReactionCapability = { wakes++ },
        )
        installEngine(handle)
        val controller = startService()
        try {
            awaitRunEntered(handle.runEntered, "handle.runEntered")
            executor.runAll()
            assertEquals(listOf(false, false), published)
            assertEquals(0, wakes)
            handle.status = READY_STATUS
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            executor.runAll()
            assertEquals(0, wakes)
            available = true
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            executor.runAll()
            assertEquals(listOf(false, false, true, true), published)
            assertEquals(1, wakes)
        } finally {
            handle.allowRunReturn.countDown()
            controller.destroy()
        }
    }

    @Test
    fun `destroyed service queued refresh cannot publish a foreground update`() {
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val published = mutableListOf<Boolean>()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor,
            bootstrapExecutor = QueueExecutor(),
            publishReactionCapability = { _, supported -> published.add(supported); true },
            wakeGatewayForReactionCapability = { },
        )
        installEngine(handle)
        val controller = startService()
        val service = controller.get()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        // The worker's linked publish and this ready refresh are both queued behind the executor.
        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        controller.destroy()
        val foregroundAfterDestroy = shadowOf(service).lastForegroundNotification
        val postedAfterDestroy = shadowOf(notificationManager()).allNotifications.size

        executor.runAll()

        // Stale queued publishes must not post a new foreground notification or any notification.
        assertSame(foregroundAfterDestroy, shadowOf(service).lastForegroundNotification)
        assertEquals(postedAfterDestroy, shadowOf(notificationManager()).allNotifications.size)
        // The only reaction publish is the teardown withdrawal: stale status and refresh publishes publish nothing.
        assertEquals(listOf(false), published)
        handle.allowRunReturn.countDown()
    }

    @Test
    fun `event notification refresh is submitted to the serialized executor`() {
        val notifications = QueueExecutor()
        val bootstrap = QueueExecutor()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = notifications, bootstrapExecutor = bootstrap)
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        try {
            GoogleMessagesLinkService.onLinkEvent("conn", "ready")
            assertEquals("the event queues exactly one notification task", 1, notifications.size)

            // Readiness runs on its own executor. Outside a receive run it records no support proof, so it adds no task.
            bootstrap.runAll()
            assertEquals("readiness outside a live run adds no capability publish", 1, notifications.size)
        } finally {
            controller.destroy()
        }
    }

    @Test fun `diagnostic callbacks never schedule typing readiness or notification work`() {
        val executor = QueueExecutor()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = executor, typingExecutor = executor,
            bootstrapExecutor = executor, eligibilityExecutor = executor,
        )
        installEngine(StatusHandle(UNLINKED_STATUS))
        val controller = createService()
        listOf("native_prepare", "conversation_refresh", "conversation_scan", "conversation_rpc").forEach { kind ->
            GoogleMessagesLinkService.onLinkEvent(kind, "fixed_diagnostic")
        }
        assertEquals(0, executor.size)
        controller.destroy()
    }

    @Test
    fun `link events record refreshed capability facts while Run blocks`() {
        val handle = MutableStatusRunHandle()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = Executor(Runnable::run))
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        val status = checkNotNull(persistedLinkStatus())
        assertEquals(NativeRcsLinkState.LINKED, status.state)
        assertTrue(status.health)
        assertTrue(status.phoneResponsive)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `ready records lifecycle before proactive eligibility enumeration`() {
        seedOwnedConversation()
        val handle = MutableStatusRunHandle()
        val observedStatus = AtomicReference<NativeRcsLinkStatus?>()
        val port = CountingEligibilityPort { observedStatus.set(persistedLinkStatus()) }
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = Executor(Runnable::run),
            bootstrapExecutor = QueueExecutor(),
            eligibilityPortFactory = { port },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(1, port.publishes.get())
        val status = checkNotNull(observedStatus.get())
        assertEquals(NativeRcsLinkState.LINKED, status.state)
        assertTrue(status.health)
        assertTrue(status.phoneResponsive)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `ready and recovered publish eligibility for linked mapped conversations`() {
        seedOwnedConversation()
        val handle = MutableStatusRunHandle()
        val port = CountingEligibilityPort()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            notificationExecutor = Executor(Runnable::run),
            bootstrapExecutor = QueueExecutor(),
            eligibilityPortFactory = { port },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        GoogleMessagesLinkService.onLinkEvent("conn", "recovered")

        assertEquals(2, port.publishes.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `index stale records lifecycle and queues eligibility publication`() {
        seedOwnedConversation()
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val port = CountingEligibilityPort()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            eligibilityExecutor = executor,
            notificationExecutor = Executor(Runnable::run),
            bootstrapExecutor = QueueExecutor(),
            eligibilityPortFactory = { port },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("index", "stale")

        val status = checkNotNull(persistedLinkStatus())
        assertEquals(NativeRcsLinkState.LINKED, status.state)
        assertTrue(status.health)
        assertTrue(status.phoneResponsive)
        assertEquals(1, executor.size)
        executor.runAll()
        assertEquals(1, port.publishes.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Unenrolled
    @Test fun `refused lifecycle prevents index stale eligibility publication`() {
        assertNull(NativeGateway.open(context))
        val handle = StatusHandle(READY_STATUS)
        val executor = QueueExecutor()
        val port = CountingEligibilityPort()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            eligibilityExecutor = executor,
            notificationExecutor = Executor(Runnable::run),
            eligibilityPortFactory = { port },
        )
        installEngine(handle)
        val controller = createService()
        assertNotNull(LinkRuntime.handleLease(context))
        GoogleMessagesLinkService.onLinkEvent("index", "stale")

        assertEquals(0, executor.size)
        // Unenrolled core has no owned conversations, so the port can only show no publication, not the enumeration.
        assertEquals(0, port.publishes.get())
        controller.destroy()
    }

    @Test fun `conversation updates continue to coalesce eligibility publication`() {
        seedOwnedConversation()
        val handle = MutableStatusRunHandle()
        val executor = QueueExecutor()
        val port = CountingEligibilityPort()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            eligibilityExecutor = executor,
            notificationExecutor = Executor(Runnable::run),
            bootstrapExecutor = QueueExecutor(),
            eligibilityPortFactory = { port },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
        GoogleMessagesLinkService.onLinkEvent("conversation", "updated")

        assertEquals(1, executor.size)
        executor.runAll()
        assertEquals(1, port.publishes.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `conversation updates and recovered streams refresh the index inside the full bootstrap interval`() {
        val handle = RefreshTrackingHandle(listOf("ok", "ok"))
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
        executor.runAll()
        GoogleMessagesLinkService.onLinkEvent("conn", "recovered")
        executor.runAll()

        assertEquals(2, handle.refreshes.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `readiness reuses a usable index instead of rescanning it`() {
        val handle = object : MutableStatusRunHandle() {
            val ensures = AtomicInteger()
            val rescans = AtomicInteger()
            override fun ensureConversationIndex(): String = "{\"code\":\"ok\"}".also { ensures.incrementAndGet() }
            override fun refreshConversationIndex(): String = "{\"code\":\"ok\"}".also { rescans.incrementAndGet() }
        }
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()

        assertEquals("ensures=1 rescans=0", "ensures=${handle.ensures.get()} rescans=${handle.rescans.get()}")
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `conversation update starts sends before transient bootstrap and throttles subsequent passes`() {
        val events = mutableListOf<String>()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = """{"code":"ok","index":"reused"}""".also { events += "ensure" }
            override fun refreshConversationIndex(): String = """{"code":"ok"}""".also { events += "rescan" }
        }
        val executor = QueueExecutor()
        var now = 1_000L
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            currentTimeMillis = { now },
            bootstrapFactory = { _, _, _ -> emptyBootstrap(events, snapshot = "{}") },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        val work = RcsNativeSendWork(
            enabled = { true }, candidates = { events += "send"; emptyList() },
            execute = {}, current = { true }, executor = Executor(Runnable::run),
        )
        GoogleMessagesLinkService::class.java.getDeclaredField("nativeRcsSendWork").apply { isAccessible = true }.set(controller.get(), work)
        try {
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertTrue(events.indexOf("send") in 0 until events.indexOf("snapshot"))
            assertTrue("rescan" !in events)
            assertEquals(1, events.count { it == "ensure" })
            now += 299_999L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(1, events.count { it == "snapshot" })
            now += 1L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(2, events.count { it == "snapshot" })
        } finally {
            controller.destroy()
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `stopped full bootstrap does not advance the interval`() {
        val events = mutableListOf<String>()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex() = """{"code":"ok","index":"reused"}"""
        }
        val executor = QueueExecutor()
        var bootstrapCurrent = false
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            currentTimeMillis = { 1_000L },
            bootstrapFactory = { _, _, _ -> emptyBootstrap(events, current = { bootstrapCurrent }) },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        try {
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(0, events.count { it == "snapshot" })
            bootstrapCurrent = true
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(1, events.count { it == "snapshot" })
        } finally {
            controller.destroy()
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `local capture and progressed command wakes invalidate the bootstrap unresolved cache`() {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex() = """{"code":"ok","index":"reused"}"""
        }
        val executor = QueueExecutor()
        var now = 1_000L
        val resolved = mutableListOf<String>()
        val snapshot = """{"code":"conversation_candidate_snapshot","complete":true,"conversations":[{"google_conversation_id":"google-a","classification":"eligible","group":false,"last_message_ms":500,"participants":[{"raw_number":"+15550009999","visible":true,"self":true},{"raw_number":"+15550000001","visible":true,"self":false}]}]}"""
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            currentTimeMillis = { now },
            bootstrapFactory = { _, _, current ->
                RcsLinkBootstrap(
                    core = object : RcsBootstrapCorePort {
                        override fun ownedGoogleIds() = emptySet<String>()
                        override fun resolve(candidates: List<Pair<String, String>>) = candidates.map { (_, id) ->
                            resolved += id
                            uniffi.peppy_mobile_bindings.NativeRcsBootstrapResolution.Missing
                        }
                        override fun tuple(snapshot: JSONObject) = RcsNativeContextTuple(1u, 1u, 1u)
                        override fun revision(conversationId: String) = 1uL
                        override fun lifecycleGeneration() = 1uL
                        override fun verify(observation: String, nowMs: Long) = uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict(
                            uniffi.peppy_mobile_bindings.NativeRcsMappingVerification.MAPPED,
                            null,
                        )
                        override fun claim(json: String) = uniffi.peppy_mobile_bindings.NativeRcsLinkOwnershipClaimOutcome.CLAIMED
                    },
                    link = object : RcsBootstrapLinkPort {
                        override fun candidateSnapshot() = snapshot
                        override fun observe(request: String) = """{"code":"ok","observation":"proof"}"""
                    },
                    routeReader = { error("no route") },
                    clock = object : RcsBootstrapClock { override fun nowMs() = now },
                    current = current,
                )
            },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        try {
            GoogleMessagesLinkService.registerSendWake()

            // First full bootstrap resolves google-a and records cooldown.
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(listOf("google-a"), resolved)

            // Next full bootstrap (5 min later) skips google-a because it is cooled down.
            resolved.clear()
            now += 5 * 60 * 1000L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertTrue(resolved.isEmpty())

            // Non-progress wake does not invalidate cooldown.
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = false)
            now += 5 * 60 * 1000L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertTrue(resolved.isEmpty())

            // Local conversation capture invalidates cooldown.
            dev.peppy.mobile.RcsSendWake.notifyLocalConversationsCaptured()
            now += 5 * 60 * 1000L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(listOf("google-a"), resolved)

            // Progressed command wake also invalidates cooldown.
            resolved.clear()
            dev.peppy.mobile.RcsSendWake.notifyCommandsJournaled(commandsProgressed = true)
            now += 5 * 60 * 1000L
            GoogleMessagesLinkService.onLinkEvent("conversation", "updated")
            executor.runAll()
            assertEquals(listOf("google-a"), resolved)
        } finally {
            controller.destroy()
            handle.allowRunReturn.countDown()
        }
    }

    @Test fun `readiness record carries the link trigger and the index outcome`() {
        val cases = listOf(
            """{"code":"ok","index":"reused"}""" to 1L,
            """{"code":"ok","index":"adopted"}""" to 2L,
            """{"code":"ok","index":"scanned"}""" to 3L,
            """{"code":"ok"}""" to 3L,
            """{"code":"unavailable"}""" to 4L,
        )
        for ((response, outcome) in cases) {
            val records = readinessRecords(response) { GoogleMessagesLinkService.onLinkEvent("conn", "ready") }
            val success = if (outcome == 4L) 0L else 1L
            assertEquals(listOf(Triple(1L, outcome, success)), records.map { Triple(it.field(SyncTraceField.TRIGGER), it.field(SyncTraceField.INDEX_OUTCOME), it.field(SyncTraceField.SUCCESS)) })
        }
    }

    @Test fun `retry timer and targeted requests record their own readiness triggers`() {
        val retry = readinessRecords("""{"code":"ok","index":"reused"}""") { controller -> retryCallback(controller)() }
        val targeted = readinessRecords("""{"code":"ok","index":"reused"}""") { GoogleMessagesLinkService.requestTargetedRcsBootstrap("google-a") }

        assertEquals(listOf(2L), retry.map { it.field(SyncTraceField.TRIGGER) })
        assertEquals(listOf(3L), targeted.map { it.field(SyncTraceField.TRIGGER) })
    }

    @Test fun `a coalesced rerun takes the trigger of the first request that queued it`() {
        val records = readinessRecords("""{"code":"ok","index":"reused"}""") { controller ->
            GoogleMessagesLinkService.requestTargetedRcsBootstrap("google-a") // starts the pass: trigger 3
            GoogleMessagesLinkService.onLinkEvent("conn", "ready") // queues the rerun: trigger 1
            retryCallback(controller)() // joins the queued rerun: trigger 2 is not used
        }

        assertEquals(listOf(3L, 1L), records.map { it.field(SyncTraceField.TRIGGER) })
    }

    /** Runs one readiness pass whose ensure answers [ensureResponse]; returns the pass records of this run. */
    private fun readinessRecords(ensureResponse: String, trigger: (ServiceController<GoogleMessagesLinkService>) -> Unit): List<Map<String, Long>> {
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = ensureResponse
        }
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        val lines = mutableListOf<String>()
        try {
            SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, lines::add) {
                trigger(controller)
                executor.runAll()
            }
        } finally {
            controller.destroy()
            handle.allowRunReturn.countDown()
        }
        return lines.map(::readinessFields).filter { it["event"] == SyncTraceEvent.LINK_READINESS.code }
    }

    private fun retryCallback(controller: ServiceController<GoogleMessagesLinkService>): () -> Unit {
        val retry = GoogleMessagesLinkService::class.java.getDeclaredField("blockedSendRetry").apply { isAccessible = true }.get(controller.get())
        @Suppress("UNCHECKED_CAST")
        return BlockedSendRetry::class.java.getDeclaredField("retry").apply { isAccessible = true }.get(retry) as () -> Unit
    }

    /** Parses `key=value` diagnostic tokens; every key and value is numeric. */
    private fun readinessFields(line: String): Map<String, Long> = line.split(' ').associate { it.substringBefore('=') to it.substringAfter('=').toLong() }

    private fun Map<String, Long>.field(field: SyncTraceField): Long = getValue(field.code.toString())

    @Test fun `full index scan invalidates the sweep memo before requesting a sweep`() {
        val events = mutableListOf<String>()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = """{"code":"ok","index":"scanned"}"""
        }
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            invalidateSweepMemo = { events += "invalidate" },
            receiveSweep = { _, _ -> events += "sweep" },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()

        assertEquals(listOf("invalidate", "sweep"), events)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `scanned, unlabelled or other index results invalidate the sweep memo before the sweep`() {
        listOf("""{"code":"ok","index":"scanned"}""", """{"code":"ok"}""", """{"code":"ok","index":"other"}""").forEach { response ->
            assertEquals(listOf("invalidate", "sweep"), readinessEvents(response))
        }
    }

    @Test fun `reused, adopted and non-ok index results do not invalidate the sweep memo`() {
        assertEquals(listOf("sweep"), readinessEvents("""{"code":"ok","index":"reused"}"""))
        assertEquals(listOf("sweep"), readinessEvents("""{"code":"ok","index":"adopted"}"""))
        assertEquals(emptyList<String>(), readinessEvents("""{"code":"failed","index":"scanned"}"""))
    }

    @Test fun `readiness retries after an incomplete index and recovers owned conversations after refresh`() {
        val events = mutableListOf<String>()
        val handle = RefreshTrackingHandle(listOf("stale", "ok"), events)
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap(events) },
            receiveSweepExecutor = Executor(Runnable::run),
            receiveSweep = { _, _ -> events += "sweep-owned" },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        assertEquals(1, executor.size)
        executor.runAll()
        GoogleMessagesLinkService.onLinkEvent("conn", "recovered")
        executor.runAll()

        assertEquals(listOf("refresh:stale", "refresh:ok", "snapshot", "sweep-owned"), events)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test
    fun `Run event overflow records the fixed diagnostic code`() {
        val events = java.util.Collections.synchronizedList(mutableListOf<String>())
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            sleeper = { throw InterruptedException() },
        )
        installEngine(OverflowHandle())

        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, events::add, recordingThread = null) {
            val controller = startService()
            awaitWorkerExit(controller.get())
            assertTrue(events.contains("event=27 session=1 timestamp_ms=10 trace=0 29=18"))
            controller.destroy()
        }
    }

    @Test
    fun `terminal notification is detached and published before destroy`() {
        grantNotificationPermission()
        val executor = QueueExecutor()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = executor)
        installEngine(StatusHandle(NEEDS_RELINK_STATUS))

        val controller = startService()

        awaitWorkerExit(controller.get())
        // Attention is posted synchronously by the worker, before destroy can intervene.
        assertAttentionPosted()
        controller.destroy()
    }

    @Test
    fun `terminal attention fences queued foreground updates`() {
        grantNotificationPermission()
        val executor = QueueExecutor()
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = executor)
        installEngine(StatusHandle(NEEDS_RELINK_STATUS))

        val controller = startService()
        val service = controller.get()

        awaitWorkerExit(service)
        val attention = assertAttentionPosted()
        val foreground = shadowOf(service).lastForegroundNotification
        executor.runAll()
        // The queued refresh is fenced: neither the foreground notification nor the attention post changes.
        assertSame(foreground, shadowOf(service).lastForegroundNotification)
        assertSame(attention, attentionPost())
        controller.destroy()
    }

    @Unenrolled
    @Test
    fun `failed lifecycle fence prevents native link open`() {
        assertNull(NativeGateway.open(context))
        var opens = 0
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, host: LinkHost): LinkHandle = StatusHandle(UNLINKED_STATUS).also { opens++ }
        }
        LinkTestDeps.storeFactory = { EmptyStore }

        val controller = startService()

        awaitWorkerExit(controller.get())
        assertEquals(0, opens)
        controller.destroy()
    }

    @Test
    fun `pairing service observation does not record unlinked`() {
        var elapsed = 0L
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            elapsedRealtime = { elapsed },
            sleeper = { elapsed += it },
        )
        installEngine(StatusHandle(UNLINKED_STATUS))
        val pairing = LinkRuntime.tryBeginPairing()!!

        val controller = startService()

        awaitWorkerExit(controller.get())
        // Prestart writes unknown as UNAVAILABLE; UNLINKED means the guard failed.
        assertEquals(NativeRcsLinkState.UNAVAILABLE, persistedLinkState())
        assertTrue(LinkRuntime.endPairing(pairing))
        controller.destroy()
    }

    @Test
    fun `unlinked status read before a completed pairing fence is not recorded`() {
        val statusRead = CountDownLatch(1)
        val allowSubmission = CountDownLatch(1)
        installEngine(GatedFirstStatusHandle(statusRead, allowSubmission))

        val controller = startService()
        val service = controller.get()
        try {
            assertTrue(statusRead.await(1, TimeUnit.SECONDS))
            val pairing = LinkRuntime.tryBeginPairing()!!
            assertTrue(LinkCoreBridge.recordPreStart(ApplicationProvider.getApplicationContext<android.content.Context>()))
            assertTrue(LinkRuntime.endPairing(pairing))
            allowSubmission.countDown()
            awaitWorkerExit(service)
            // Prestart writes unknown as UNAVAILABLE; UNLINKED means the guard failed.
            assertEquals(NativeRcsLinkState.UNAVAILABLE, persistedLinkState())
        } finally {
            allowSubmission.countDown()
            controller.destroy()
        }
    }

    @Test
    fun `destroy preserves an in-flight terminal lifecycle write and suppresses attention`() {
        listOf(NEEDS_RELINK_STATUS, SIGNED_OUT_STATUS).forEach { terminalStatus ->
            val recordEntered = CountDownLatch(1)
            val releaseRecord = CountDownLatch(1)
            val notificationExecutor = QueueExecutor()
            grantNotificationPermission()
            // Positive control: without destroy, the same terminal run reaches and posts attention.
            LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = QueueExecutor())
            installEngine(TerminalAfterRunHandle(terminalStatus))
            val control = startService()
            awaitWorkerExit(control.get())
            assertAttentionPosted()
            control.destroy()
            notificationManager().cancelAll()
            LinkRuntime.resetForTest()
            LinkCoreBridge.resetForTest()

            LinkCoreBridge.beforeLifecycleWriteForTest = { status ->
                if (status.state == LinkStatus.parse(terminalStatus).state) {
                    recordEntered.countDown()
                    awaitReleaseIgnoringInterrupts(releaseRecord)
                }
            }
            LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(notificationExecutor = notificationExecutor)
            installEngine(TerminalAfterRunHandle(terminalStatus))
            val controller = startService()
            val service = controller.get()
            // The content-free promotion is synchronous; read it before destroy, which clears the shadow's state.
            val promotion = shadowOf(service).lastForegroundNotification
            var destroyed = false
            try {
                assertTrue(recordEntered.await(1, TimeUnit.SECONDS))

                controller.destroy()
                destroyed = true
                releaseRecord.countDown()

                assertTrue("worker did not exit", service.joinWorker())
                synchronized(LinkCoreBridge) { /* Wait for the in-flight lifecycle write. */ }
                assertEquals(
                    if (LinkStatus.parse(terminalStatus).state == "needs_relink") NativeRcsLinkState.NEEDS_RELINK else NativeRcsLinkState.SIGNED_OUT,
                    persistedLinkState(),
                )
                // The initial content-free foreground promotion was posted before destroy.
                assertNotNull(promotion)
                // Destroy suppresses attention for the terminal status recorded after the run.
                assertNull(attentionPost())
                LinkRuntime.resetForTest()
                LinkCoreBridge.resetForTest()
            } finally {
                releaseRecord.countDown()
                if (!destroyed) controller.destroy()
            }
        }
    }

    @Test
    fun `destroy returns while worker is blocked opening native handle`() {
        val openEntered = CountDownLatch(1)
        val releaseOpen = CountDownLatch(1)
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, host: LinkHost): LinkHandle {
                openEntered.countDown()
                releaseOpen.await()
                return StatusHandle(UNLINKED_STATUS)
            }
        }
        LinkTestDeps.storeFactory = { EmptyStore }
        val controller = startService()
        assertTrue(openEntered.await(1, TimeUnit.SECONDS))

        val startedAt = System.nanoTime()
        controller.destroy()
        val elapsedMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startedAt)

        assertTrue("destroy blocked for $elapsedMs ms", elapsedMs < 250)
        releaseOpen.countDown()
    }

    @Test fun `conn ready starts one typing host and a repeated ready does not start a second`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        assertEquals(0, typing.transport.starts.get())

        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(1, typing.transport.starts.get())
        assertTrue(typing.transport.running)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `unlink stops the typing host and disables the bridge`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        assertTrue(typing.transport.running)

        LinkRuntime.resetLocalState(ApplicationProvider.getApplicationContext())

        assertFalse(typing.transport.running)
        assertTrue(typing.core.disables.get() > 0)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `link loss stops the typing host and disables the bridge`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        assertTrue(typing.transport.running)

        handle.status = LINKED_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "temporary_error")

        assertFalse(typing.transport.running)
        assertTrue(typing.core.disables.get() > 0)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `vault lock or credential loss stops the typing host and disables the bridge`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        assertTrue(typing.transport.running)

        typing.session = null
        GoogleMessagesLinkService.onLinkEvent("conn", "temporary_error")

        assertFalse(typing.transport.running)
        assertTrue(typing.core.disables.get() > 0)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `service destroy stops the typing host and disables the bridge`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        assertTrue(typing.transport.running)

        controller.destroy()

        // Typing stops without any queued capability work having run.
        assertFalse(typing.transport.running)
        assertTrue(typing.core.disables.get() > 0)
        assertEquals("no capability call before the held queue is drained", emptyList<String>(), typing.capability.toList())

        // Draining now runs only the teardown withdrawals: the queued start-up and readiness publishes are stale.
        typing.notifications.runAll()
        assertEquals(
            listOf("reaction:false", "wake", "group:false", "wake"),
            typing.capability.toList(),
        )
        handle.allowRunReturn.countDown()
    }

    @Test fun `destroyed service cannot start a queued typing update`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val executor = QueuedExecutor()
        installTypingHooks(typing, typingExecutor = executor)
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        goLinkedAndRunning(handle)
        controller.destroy()
        executor.runAll()

        assertEquals(0, typing.transport.starts.get())
        handle.allowRunReturn.countDown()
    }

    @Test fun `typing host never starts while the native RCS gate is off`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        installTypingHooks(typing, nativeRcs = false)
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(0, typing.transport.starts.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `conn recovered restarts the typing host after a stop caused by link loss`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture()
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        handle.status = LINKED_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "temporary_error")
        assertFalse(typing.transport.running)

        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "recovered")

        assertEquals(2, typing.transport.starts.get())
        assertTrue(typing.transport.running)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    private fun assertTypingStartsWithPeers(peers: Boolean?) {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture().apply { this.peers = peers }
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(1, typing.transport.starts.get())
        assertTrue(typing.transport.running)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `present peers start the typing host as before`() = assertTypingStartsWithPeers(true)

    @Test fun `unknown peers start the typing host as before`() = assertTypingStartsWithPeers(null)

    @Test fun `absent peers stop the typing host instead of starting it`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture().apply { peers = false }
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")

        assertEquals(0, typing.transport.starts.get())
        assertFalse(typing.transport.running)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `peers changes re-evaluate the typing host through the runtime listener`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture().apply { peers = true }
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        assertTrue(typing.transport.running)

        typing.peers = false
        RemoteMessagingRuntime.peersListener?.invoke()
        assertFalse(typing.transport.running)

        typing.peers = true
        RemoteMessagingRuntime.peersListener?.invoke()
        assertEquals(2, typing.transport.starts.get())
        assertTrue(typing.transport.running)
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `repeated absent peers stop the typing bridge once until peers return`() {
        val handle = MutableStatusRunHandle()
        val typing = TypingFixture().apply { peers = false }
        val controller = startTypingService(handle, typing)
        goLinkedAndRunning(handle)
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        val stops = typing.core.disables.get()
        assertTrue(stops > 0)

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        RemoteMessagingRuntime.peersListener?.invoke()
        assertEquals(stops, typing.core.disables.get())

        typing.peers = true
        RemoteMessagingRuntime.peersListener?.invoke()
        typing.peers = false
        RemoteMessagingRuntime.peersListener?.invoke()
        assertEquals(stops + 1, typing.core.disables.get())
        controller.destroy()
        handle.allowRunReturn.countDown()
    }

    @Test fun `typing peers listener is registered while the service is active and cleared on destroy`() {
        val handle = MutableStatusRunHandle()
        val controller = startTypingService(handle, TypingFixture())
        assertNotNull(RemoteMessagingRuntime.peersListener)

        controller.destroy()

        assertNull(RemoteMessagingRuntime.peersListener)
        handle.allowRunReturn.countDown()
    }

    private fun startTypingService(handle: MutableStatusRunHandle, typing: TypingFixture): ServiceController<GoogleMessagesLinkService> {
        installTypingHooks(typing)
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")
        assertEquals("no capability call before run() is entered", emptyList<String>(), typing.capability.toList())
        return controller
    }

    /**
     * Waits up to five seconds for a fake handle to enter run(). The wait costs time only when it fails: a timeout fails
     * with the top frames of every live thread, which include the service worker and the lifecycle and bootstrap executors.
     */
    private fun awaitRunEntered(latch: CountDownLatch, name: String) {
        if (!latch.await(5, TimeUnit.SECONDS)) fail("$name not reached within 5 s; threads: ${threadStacks()}")
    }

    /** The top frames of every live thread, for a failed startup wait. */
    private fun threadStacks(): String = Thread.getAllStackTraces().entries
        .sortedBy { it.key.name }
        .joinToString(" | ") { (thread, frames) ->
            "${thread.name}[${frames.take(6).joinToString(";") { "${it.className}.${it.methodName}:${it.lineNumber}" }}]"
        }

    /** Typing starts only from a running linked status; the service run is entered in the linked, not running state. */
    private fun goLinkedAndRunning(handle: MutableStatusRunHandle) {
        handle.status = READY_STATUS
        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
    }

    private fun installTypingHooks(
        typing: TypingFixture,
        nativeRcs: Boolean = true,
        typingExecutor: Executor = Executor(Runnable::run),
    ) {
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = nativeRcs
        val direct = Executor(Runnable::run)
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            // Held: capability publishes and wakes run only when a test drains this queue, never during startup.
            notificationExecutor = typing.notifications,
            eligibilityExecutor = direct,
            bootstrapExecutor = direct,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = direct,
            receiveSweep = { _, _ -> },
            typingBridgeFactory = { context ->
                TypingBridge(context = context, host = typing.transport, executor = direct, client = { typing.core })
            },
            typingSession = { typing.session },
            typingExecutor = typingExecutor,
            peersPresent = { typing.peers },
            publishGroupMemberChangeCapability = { _, supported -> typing.capability += "group:$supported"; true },
            wakeGatewayForGroupMemberChangeCapability = { typing.capability += "wake" },
            publishReactionCapability = { _, supported -> typing.capability += "reaction:$supported"; true },
            wakeGatewayForReactionCapability = { typing.capability += "wake" },
        )
    }

    private class TypingFixture {
        val transport = FakeLiveTypingHost()
        val core = FakeTypingCore()
        /** Every capability publish and wake this fixture's service made, in order. */
        val capability: MutableList<String> = java.util.Collections.synchronizedList(mutableListOf<String>())
        val notifications = QueueExecutor()
        @Volatile var session: TypingCredentials? = TypingCredentials("https://example.test", "bearer", "gateway", 1)
        @Volatile var peers: Boolean? = null
    }

    private class FakeLiveTypingHost : TypingTransport {
        val starts = AtomicInteger()
        @Volatile var running = false
        override fun start(credentials: LiveTypingCredentials, listener: LiveTypingListener) {
            starts.incrementAndGet()
            running = true
        }
        override fun stop() { running = false }
        override fun send(frameJson: String) = true
    }

    private class FakeTypingCore : TypingCore {
        val disables = AtomicInteger()
        override fun enable(context: NativeLiveEnableContext, clock: NativeLiveClock): ULong = 1UL
        override fun setSharing(enabled: Boolean) = Unit
        override fun disable() { disables.incrementAndGet() }
        override fun receiveContext(googleConversationId: String): TypingReceiveContext? = null
        override fun ownedGoogleConversationId(conversationId: String): String? = null
        override fun seal(
            conversationId: String,
            gatewayDeviceId: String,
            participant: String?,
            state: NativeTypingState,
            clock: NativeLiveClock,
        ): NativeLiveOutbound? = null
        override fun open(frameJson: String, clock: NativeLiveClock): NativeLiveOutcome = NativeLiveOutcome(1UL, null, null, null, emptyList())
        override fun counters(): List<Pair<Int, Long>>? = null
    }

    private class QueuedExecutor : Executor {
        private val tasks = ArrayDeque<Runnable>()
        override fun execute(command: Runnable) { tasks += command }
        fun runAll() { while (tasks.isNotEmpty()) tasks.removeFirst().run() }
    }

    /** Runs one readiness pass whose index ensure returns [response]; yields the hook calls in order. */
    private fun readinessEvents(response: String): List<String> {
        val events = mutableListOf<String>()
        val handle = object : MutableStatusRunHandle() {
            override fun ensureConversationIndex(): String = response
        }
        val executor = QueueExecutor()
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = executor,
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
            receiveSweepExecutor = Executor(Runnable::run),
            invalidateSweepMemo = { events += "invalidate" },
            receiveSweep = { _, _ -> events += "sweep" },
        )
        installEngine(handle)
        val controller = startService()
        awaitRunEntered(handle.runEntered, "handle.runEntered")

        GoogleMessagesLinkService.onLinkEvent("conn", "ready")
        executor.runAll()

        controller.destroy()
        handle.allowRunReturn.countDown()
        return events
    }

    /**
     * Creates the service and records it for [awaitQueuedLinkWork]. A default typing bridge gets its own executor
     * here, so cleanup can wait for the bridge's queued stop; a test's own bridge factory is kept as it is.
     */
    private fun createService(): ServiceController<GoogleMessagesLinkService> {
        val app = context as LinkTestApplication
        if (app.service.typingBridgeFactory === LinkServiceDeps.DEFAULTS.typingBridgeFactory) {
            app.service = app.service.copy(typingBridgeFactory = { application ->
                val executor = Executors.newSingleThreadExecutor()
                typingBridgeExecutors += executor
                TypingBridge(application, executor = executor)
            })
        }
        return Robolectric.buildService(GoogleMessagesLinkService::class.java).create()
            .also(serviceControllers::add)
    }

    @Test fun `live trigger store keeps the newest record and evicts the oldest conversation past the cap`() {
        val service = createService().get()
        service.offerLiveTrigger("google-a", 2_000L, "newer")
        service.offerLiveTrigger("google-a", 1_000L, "older")
        assertEquals("newer", service.peekLiveTrigger("google-a")?.recordJson)

        for (index in 0 until 63) service.offerLiveTrigger("google-$index", 1L, "record-$index")
        assertNotNull(service.peekLiveTrigger("google-a"))
        service.offerLiveTrigger("google-63", 1L, "record-63")
        assertNull(service.peekLiveTrigger("google-a"))
        assertEquals("record-0", service.peekLiveTrigger("google-0")?.recordJson)
    }

    @Test fun `first bootstrap retains current lease triggers and discards older lease triggers`() {
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = QueueExecutor(),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
        )
        installEngine(StatusHandle(LINKED_STATUS))
        val service = createService().get()
        val lease = checkNotNull(LinkRuntime.handleLease(context))
        service.offerLiveTrigger("current", 1L, "current", lease.generation)
        service.offerLiveTrigger("old", 1L, "old", lease.generation - 1)
        val generation = GoogleMessagesLinkService::class.java.getDeclaredField("lifecycleGeneration").apply { isAccessible = true }.getLong(service)
        GoogleMessagesLinkService::class.java.getDeclaredMethod("currentBootstrap", Long::class.javaPrimitiveType)
            .apply { isAccessible = true }.invoke(service, generation)
        assertNotNull(service.peekLiveTrigger("current"))
        assertNull(service.peekLiveTrigger("old"))
    }

    @Test fun `retired lease cannot replace or enqueue triggers after bootstrap replacement`() {
        GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest = true
        LinkTestDeps.service = LinkServiceDeps.DEFAULTS.copy(
            bootstrapExecutor = QueueExecutor(),
            bootstrapFactory = { _, _, _ -> emptyBootstrap() },
        )
        val service = createService().get()
        val lease1 = LinkHandleLease(StatusHandle(LINKED_STATUS), 10L)
        val lease2 = LinkHandleLease(StatusHandle(LINKED_STATUS), 11L)
        val workerLease = GoogleMessagesLinkService::class.java.getDeclaredField("workerLease").apply { isAccessible = true }
        val generation = GoogleMessagesLinkService::class.java.getDeclaredField("lifecycleGeneration").apply { isAccessible = true }.getLong(service)
        val bootstrap = GoogleMessagesLinkService::class.java.getDeclaredMethod("currentBootstrap", Long::class.javaPrimitiveType).apply { isAccessible = true }
        workerLease.set(service, lease1)
        bootstrap.invoke(service, generation)
        workerLease.set(service, lease2)
        bootstrap.invoke(service, generation)

        service.offerLiveTrigger("current", 1L, "new", lease2.generation)
        service.offerLiveTrigger("current", 100L, "stale", lease1.generation)
        assertEquals("new", service.peekLiveTrigger("current", lease2.generation)?.recordJson)
        assertNull(service.peekLiveTrigger("current", lease1.generation))
        service.offerLiveTrigger("absent", 100L, "stale", lease1.generation)
        assertNull(service.peekLiveTrigger("absent"))
        val drain = GoogleMessagesLinkService::class.java.getDeclaredField("targetedBootstrap").apply { isAccessible = true }.get(service)
        val entries = drain.javaClass.getDeclaredField("entries").apply { isAccessible = true }.get(drain) as Map<*, *>
        assertFalse(entries.containsKey("absent"))
    }

    @Test fun `clearing a consumed live trigger leaves a newer replacement in place`() {
        val service = createService().get()
        service.offerLiveTrigger("google-b", 5L, "old")
        val consumed = checkNotNull(service.peekLiveTrigger("google-b"))
        service.offerLiveTrigger("google-b", 6L, "new")

        service.clearLiveTrigger("google-b", consumed)
        assertEquals("new", service.peekLiveTrigger("google-b")?.recordJson)

        service.clearLiveTrigger("google-b", checkNotNull(service.peekLiveTrigger("google-b")))
        assertNull(service.peekLiveTrigger("google-b"))
    }

    @Test fun `destroying the service clears pending live triggers`() {
        val controller = createService()
        val service = controller.get()
        service.offerLiveTrigger("google-c", 1L, "record")

        controller.destroy()
        assertNull(service.peekLiveTrigger("google-c"))
    }

    private fun startService() = createService().startCommand(0, 1)

    /**
     * Waits a bounded time for a worker that ends on its own. A natural exit ends with stopSelf, so the
     * service shadow records it; a cancelled exit is not asserted here.
     */
    private fun awaitWorkerExit(service: GoogleMessagesLinkService) {
        assertTrue("worker did not exit", service.joinWorker())
        assertTrue("worker did not finish on its own", shadowOf(service).isStoppedBySelf)
    }

    private fun grantNotificationPermission() {
        shadowOf(ApplicationProvider.getApplicationContext<Application>()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun notificationManager(): NotificationManager =
        ApplicationProvider.getApplicationContext<Application>().getSystemService(NotificationManager::class.java)

    /**
     * The attention notification is the auto-cancel post at the service id. The detached foreground
     * notification stays posted at that id but is ongoing, so the flag tells them apart.
     */
    private fun attentionPost(): Notification? =
        shadowOf(notificationManager()).getNotification(null, GoogleMessagesLinkService.NOTIFICATION_ID)
            ?.takeIf { it.flags and Notification.FLAG_AUTO_CANCEL != 0 }

    /**
     * Waits for [release] without honouring interrupts. Destroy interrupts the worker while it is parked in the
     * lifecycle write; the write must still land, so the test observes what happens after the record.
     */
    private fun awaitReleaseIgnoringInterrupts(release: CountDownLatch) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (release.count > 0 && System.nanoTime() < deadline) Thread.onSpinWait()
        check(release.count == 0L) { "lifecycle write was never released" }
    }

    /** Asserts the attention notification is posted, with its attention text. */
    private fun assertAttentionPosted(): Notification {
        val attention = checkNotNull(attentionPost()) { "no attention notification posted" }
        val expected = ApplicationProvider.getApplicationContext<Application>().getString(R.string.peppy_google_messages_link_notif_text_attention)
        assertEquals(expected, attention.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
        return attention
    }

    /** Seeds one owned conversation through the real core, so each enumeration calls [CountingEligibilityPort.publish]. */
    private fun seedOwnedConversation() {
        val client = checkNotNull(NativeGateway.open(context))
        val conversationId = UUID.randomUUID().toString()
        val googleConversationId = "google-${UUID.randomUUID()}"
        val now = System.currentTimeMillis()
        client.captureIncoming(NativeIncomingSms(conversationId, LINK_TEST_PEER, "", "link-$conversationId", true))
        client.recordRcsLinkLifecycle(NativeRcsLinkState.LINKED, true, true, true, now, now)
        claimWithDetector(client, conversationId, googleConversationId, mappingRevision = 1, providerRowId = 11, now = now)
    }

    /** Counts publications; [onPublish] observes the core at the moment an enumeration publishes. */
    private class CountingEligibilityPort(private val onPublish: () -> Unit = {}) : RcsEligibilityPublisherPort {
        val publishes = AtomicInteger()
        override fun publish(publications: List<NativeRcsEligibilityPublication>, nowMs: Long): UInt {
            publishes.incrementAndGet()
            onPublish()
            return publications.size.toUInt()
        }
    }

    private fun installEngine(vararg handles: LinkHandle) {
        val next = ArrayDeque(handles.toList())
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, host: LinkHost): LinkHandle = next.removeFirst()
        }
        LinkTestDeps.storeFactory = { EmptyStore }
    }

    private object EmptyStore : LinkStateStorage {
        override fun read(): ByteArray = ByteArray(0)
        override fun write(state: ByteArray) = Unit
        override fun wipe() = Unit
    }

    private open class StatusHandle(private val currentStatus: String) : LinkHandle {
        @Volatile var closed = false
        override fun pair(cookiesJson: ByteArray) = Unit
        override fun relink() = Unit
        override fun run() = Unit
        override fun checkHealth(): Long = -1
        override fun unlink() = Unit
        override fun stop() = Unit
        open override fun close() { closed = true }
        override fun status(): String = currentStatus
        override fun refreshConversationIndex(): String = "{\"code\":\"ok\"}"
    }

    private class FenceHandle : StatusHandle(LINKED_STATUS) {
        val closeCalled = CountDownLatch(1)
        val runEntered = CountDownLatch(1)
        val interruptObserved = CountDownLatch(1)
        val runRejected = CountDownLatch(1)
        val runCalls = AtomicInteger()
        override fun close() {
            super.close()
            closeCalled.countDown()
        }
        /** Holds the native run until close, absorbing the cancellation interrupt, then rejects admission. */
        override fun run() {
            runCalls.incrementAndGet()
            runEntered.countDown()
            awaitCloseAbsorbingInterrupts()
            if (closed) {
                runRejected.countDown()
                throw Exception("link_closed")
            }
        }
        private fun awaitCloseAbsorbingInterrupts() {
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
            while (closeCalled.count > 0 && System.nanoTime() < deadline) {
                try {
                    closeCalled.await(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
                } catch (_: InterruptedException) {
                    interruptObserved.countDown()
                }
            }
        }
    }

    /** Blocks the first status read until released; that read still reports [UNLINKED_STATUS]. */
    private class GatedFirstStatusHandle(
        private val statusRead: CountDownLatch,
        private val allowSubmission: CountDownLatch,
    ) : StatusHandle(UNLINKED_STATUS) {
        private val statusCalls = AtomicInteger()
        override fun status(): String {
            if (statusCalls.incrementAndGet() == 1) {
                statusRead.countDown()
                allowSubmission.await(10, TimeUnit.SECONDS)
            }
            return UNLINKED_STATUS
        }
    }

    private class BlockingRunHandle : StatusHandle(LINKED_STATUS) {
        val runEntered = CountDownLatch(1)
        val allowRunReturn = CountDownLatch(1)
        override fun run() {
            runEntered.countDown()
            try {
                allowRunReturn.await()
            } catch (_: InterruptedException) {
                // Cancellation closes the native handle and interrupts the Java wrapper wait.
            }
            if (closed) throw Exception("link_closed")
        }
    }

    private class ReadyGapHandle : StatusHandle(LINKED_STATUS) {
        val runEntered = CountDownLatch(1)
        val allowRunReturn = CountDownLatch(1)
        val gapRequests = AtomicInteger()

        override fun run() {
            runEntered.countDown()
            allowRunReturn.await()
        }

        override fun fetchRcsGap(googleConversationId: String, pageToken: String): String {
            gapRequests.incrementAndGet()
            return """{"code":"ok","records":[],"signals":[],"next_cursor":"next","has_more":false}"""
        }
    }

    private class ReadySweepCore : RcsReceiveCore {
        val completions = AtomicInteger()
        private val context = NativeRcsReceiveContext(
            "core-conversation",
            "google-conversation",
            7u,
            11u,
            NativeRcsReceiveOwner.LINK,
            1_000L,
            null,
            false,
            NativeRcsContextExpectation(7u, 13u, 17u, 19u),
        )

        override fun context(googleId: String) = context
        override fun contexts() = listOf(context)
        override fun ingest(
            context: NativeRcsReceiveContext,
            record: String,
            provenance: NativeRcsObservationProvenance,
        ) = NativeRcsIngestOutcome("inserted", null)
        override fun recordProgress(context: NativeRcsReceiveContext, targetMs: Long, cursor: String) = "recorded"
        override fun complete(context: NativeRcsReceiveContext, targetMs: Long): String {
            completions.incrementAndGet()
            return "recorded"
        }
        override fun clearHint(context: NativeRcsReceiveContext) = "recorded"
        override fun invalidate(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?) = false
        override fun invalidateLive(context: NativeRcsReceiveContext, googleId: String, eventAtMs: Long?) = false
        override fun ingestReactions(googleConversationId: String, googleMessageId: String, reactions: List<NativeRcsReactionEntry>, observedAtMs: Long) = false
    }

    private class ReconnectRunHandle : StatusHandle(LINKED_STATUS) {
        val firstRunEntered = CountDownLatch(1)
        val secondRunEntered = CountDownLatch(1)
        val allowFirstRunReturn = CountDownLatch(1)
        val allowSecondRunReturn = CountDownLatch(1)
        private val runCalls = AtomicInteger()

        override fun run() {
            when (runCalls.incrementAndGet()) {
                1 -> {
                    firstRunEntered.countDown()
                    allowFirstRunReturn.await()
                    throw Exception("temporary")
                }
                2 -> {
                    secondRunEntered.countDown()
                    allowSecondRunReturn.await()
                    throw Exception("run_refused")
                }
            }
        }
    }

    private class RetryHandle : StatusHandle(LINKED_STATUS) {
        val runCalls = AtomicInteger()
        override fun run() {
            when (runCalls.incrementAndGet()) {
                1, 2 -> throw Exception("temporary")
                else -> throw Exception("run_refused")
            }
        }
    }

    private class TerminalAfterRunHandle(private val terminalStatus: String) : StatusHandle(LINKED_STATUS) {
        private val statusCalls = AtomicInteger()
        override fun status(): String = if (statusCalls.incrementAndGet() <= 2) LINKED_STATUS else terminalStatus
        override fun run() = Unit
    }

    private open class MutableStatusRunHandle : StatusHandle(LINKED_STATUS) {
        @Volatile var status = LINKED_STATUS
        val runEntered = CountDownLatch(1)
        val allowRunReturn = CountDownLatch(1)
        override fun status(): String = status
        override fun run() {
            runEntered.countDown()
            allowRunReturn.await()
        }
    }

    private class RefreshTrackingHandle(
        private val refreshCodes: List<String>,
        private val events: MutableList<String>? = null,
    ) : MutableStatusRunHandle() {
        val refreshes = AtomicInteger()

        override fun refreshConversationIndex(): String {
            val code = refreshCodes[refreshes.getAndIncrement()]
            events?.add("refresh:$code")
            return "{\"code\":\"$code\"}"
        }
    }

    private class OverflowHandle : StatusHandle(LINKED_STATUS) {
        override fun run(): Unit = throw Exception("event_overflow")
    }

    /** Run 1 fails once its readiness has been released; the candidate snapshot can hold readiness mid-pass. */
    private class SnapshotLatchHandle : MutableStatusRunHandle() {
        @Volatile var runs = 0
        val snapshotEntered = CountDownLatch(1)
        val releaseSnapshot = CountDownLatch(1)
        val secondRunEntered = CountDownLatch(1)
        val firstRunMayFail = CountDownLatch(1)
        private val snapshotCalls = AtomicInteger()

        override fun ensureConversationIndex(): String = "{\"code\":\"ok\",\"index\":\"reused\"}"

        override fun conversationCandidateSnapshot(): String {
            if (snapshotCalls.getAndIncrement() == 0) {
                snapshotEntered.countDown()
                releaseSnapshot.await()
            }
            return "{\"code\":\"conversation_candidate_snapshot_unavailable\"}"
        }

        override fun run() {
            runs += 1
            if (runs == 1) {
                runEntered.countDown()
                firstRunMayFail.await()
                throw Exception("synthetic_retry")
            }
            secondRunEntered.countDown()
            allowRunReturn.await()
        }
    }

    /** Group-rename core fake: [pending] is what discovery lists, [settled] trips on the first settlement. */
    private class FakeGroupNameCore : RcsGroupNameChangeCore {
        @Volatile var pending: List<NativeGroupNameChangeJob> = emptyList()
        val settled = CountDownLatch(1)
        val recorded = CountDownLatch(1)
        val outcomes = mutableListOf<Pair<String, NativeGroupNameChangeOutcome>>()

        override fun settleInterrupted() = settled.countDown()
        override fun pendingJobs(): List<NativeGroupNameChangeJob> = pending
        override fun begin(requestId: String): NativeGroupNameChangeAttemptDecision {
            val job = pending.firstOrNull { it.requestId == requestId } ?: return NativeGroupNameChangeAttemptDecision.NotPending
            pending = pending.filterNot { it.requestId == requestId }
            return NativeGroupNameChangeAttemptDecision.Proceed(job)
        }
        override fun recordOutcome(requestId: String, outcome: NativeGroupNameChangeOutcome, reason: NativeGroupNameChangeRefusal?) {
            outcomes += requestId to outcome
            recorded.countDown()
        }
    }

    private class QueueExecutor : Executor {
        private val tasks = java.util.concurrent.ConcurrentLinkedQueue<Runnable>()
        val size: Int get() = tasks.size
        override fun execute(command: Runnable) { tasks += command }
        fun runAll() { while (true) (tasks.poll() ?: break).run() }
    }

    private fun emptyBootstrap(
        events: MutableList<String>? = null,
        snapshot: String = "{\"code\":\"conversation_candidate_snapshot\",\"complete\":true,\"conversations\":[]}",
        current: () -> Boolean = { true },
    ) = RcsLinkBootstrap(
        core = object : RcsBootstrapCorePort {
            override fun ownedGoogleIds() = setOf("owned")
            override fun resolve(candidates: List<Pair<String, String>>) = emptyList<uniffi.peppy_mobile_bindings.NativeRcsBootstrapResolution>()
            override fun tuple(snapshot: JSONObject) = RcsNativeContextTuple(1u, 1u, 1u)
            override fun revision(conversationId: String) = 1uL
            override fun lifecycleGeneration() = 1uL
            override fun verify(observation: String, nowMs: Long) = uniffi.peppy_mobile_bindings.NativeRcsMappingVerdict(
                uniffi.peppy_mobile_bindings.NativeRcsMappingVerification.MAPPED,
                null,
            )
            override fun claim(json: String) = uniffi.peppy_mobile_bindings.NativeRcsLinkOwnershipClaimOutcome.CLAIMED
        },
        link = object : RcsBootstrapLinkPort {
            override fun candidateSnapshot(): String {
                events?.add("snapshot")
                return snapshot
            }
            override fun observe(request: String) = "{\"code\":\"ok\",\"observation\":\"proof\"}"
        },
        routeReader = { error("no candidates") },
        current = current,
    )

    private companion object {
        const val NOTIFY_THREAD = "gm-notify-test"
        const val LINKED_STATUS = """{"seq":1,"state":"linked","running":false,"healthy":false,"phone_responding":false,"last_ok_ms":0,"stop_code":""}"""
        const val PAIRING_STATUS = """{"seq":1,"state":"pairing","running":false,"healthy":false,"phone_responding":false,"last_ok_ms":0,"stop_code":""}"""
        const val UNLINKED_STATUS = """{"seq":1,"state":"unlinked","running":false,"healthy":false,"phone_responding":false,"last_ok_ms":0,"stop_code":""}"""
        const val NEEDS_RELINK_STATUS = """{"seq":1,"state":"needs_relink","running":false,"healthy":false,"phone_responding":false,"last_ok_ms":0,"stop_code":""}"""
        const val SIGNED_OUT_STATUS = """{"seq":1,"state":"signed_out","running":false,"healthy":false,"phone_responding":false,"last_ok_ms":0,"stop_code":""}"""
        const val READY_STATUS = """{"seq":2,"state":"linked","running":true,"healthy":true,"phone_responding":true,"last_ok_ms":1,"stop_code":""}"""
    }
}
