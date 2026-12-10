package dev.peppy.mobile

import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.NotificationListenerService.Ranking
import android.service.notification.NotificationListenerService.RankingMap
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationManagerCompat
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.PhoneReadDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.gateway.GatewayPolicyHost
import dev.peppy.mobile.gateway.GatewaySession
import dev.peppy.mobile.gateway.NativeGateway
import dev.peppy.mobile.notifications.NotificationAppMetadata
import dev.peppy.mobile.phoneread.AndroidPhoneReadNotifications
import dev.peppy.mobile.phoneread.AndroidPhoneReadProvider
import dev.peppy.mobile.phoneread.NativePhoneReadCore
import dev.peppy.mobile.phoneread.PhoneReadEffects
import dev.peppy.mobile.phoneread.PhoneReadMatcher
import dev.peppy.mobile.phoneread.PhoneReadRun
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import uniffi.peppy_mobile_bindings.MobileBindingsException
import uniffi.peppy_mobile_bindings.NativeClientInterface
import uniffi.peppy_mobile_bindings.NativeNotificationCapture
import uniffi.peppy_mobile_bindings.NativeNotificationCaptureOutcome

/** Local Android capture choices. Core remains the durable synchronized filter authority. */
object NotificationMirrorPreferences {
    fun enabled(context: Context) = GatewayPolicyHost(context).mirroringEnabled
    fun setEnabled(context: Context, enabled: Boolean) { GatewayPolicyHost(context).mirroringEnabled = enabled }
}

/** Outcome surfaced by the explicit settings test action; no OS notification is fabricated. */
enum class NotificationTestCaptureResult { CAPTURED, ALREADY_QUEUED, LOCKED, POLICY_BLOCKED, ERROR }

/**
 * Writes one clearly marked synthetic record directly to core. It never represents an OS
 * notification, so its key/lifetime cannot match an application notification. It may be dismissed
 * remotely, which retires only the core record and never an OS notification.
 */
internal object NotificationTestCapture {
    fun capture(
        client: NativeClientInterface?,
        permitted: Boolean,
        enqueue: () -> Unit,
        id: String = UUID.randomUUID().toString(),
    ): NotificationTestCaptureResult {
        if (!permitted) return NotificationTestCaptureResult.POLICY_BLOCKED
        if (client == null) return NotificationTestCaptureResult.LOCKED
        return try {
            // A settings test is bounded to one durable synthetic record. Repeated taps do not
            // create an unbounded history of fake notifications.
            if (client.notificationSnapshot().notifications.any {
                    it.target.notificationKey == SYNTHETIC_KEY && it.dismissible
                }) {
                return NotificationTestCaptureResult.ALREADY_QUEUED
            }
            val outcome = client.captureNotification(syntheticCapture(id))
            if (outcome == NativeNotificationCaptureOutcome.CAPTURED) {
                enqueue()
                NotificationTestCaptureResult.CAPTURED
            } else NotificationTestCaptureResult.ERROR
        } catch (_: MobileBindingsException) {
            NotificationTestCaptureResult.ERROR
        }
    }

    /** Retires dismissed synthetic records in core only; OS notifications are left to the listener. */
    fun applyDismissals(client: NativeClientInterface): Int {
        var completed = 0
        try {
            for (dismissal in client.pendingNotificationDismissals(50uL)) {
                if (dismissal.target.notificationKey != SYNTHETIC_KEY) continue
                client.removeNotification(SYNTHETIC_KEY, dismissal.instance)
                client.completeNotificationDismissal(dismissal.id)
                completed++
            }
        } catch (_: MobileBindingsException) {
            // Remaining dismissals stay pending in core and retry on the next sync pass.
        }
        return completed
    }

    /** Neutral user-visible fields: unknown app name renders generically and the body stays empty. */
    internal fun syntheticCapture(id: String): NativeNotificationCapture = NativeNotificationCapture(
        SYNTHETIC_KEY, "$SYNTHETIC_KEY:$id", "dev.peppy.mobile.synthetic",
        "", "New notification", "", null,
        System.currentTimeMillis(), true, null, false,
    )

    const val SYNTHETIC_KEY = "peppy-synthetic-test"
}

/** Synthetic records are core-only and are never inferred absent from Android's active list. */
internal object NotificationReconciliation {
    fun shouldRemoveAbsentSnapshot(key: String): Boolean = key != NotificationTestCapture.SYNTHETIC_KEY
}

data class ObservedNotificationApp(val packageName: String, val label: String)

/** The listener's production removal boundary; OS facts select the core's lifetime-safe operation. */
internal object NotificationRemovalExecutor {
    /** True exactly when core enqueued a removal envelope. */
    fun remove(client: NativeClientInterface, key: String, instance: String, activeInstances: Map<String, String>): Boolean {
        return if (key in activeInstances) {
            client.removeNotificationIfCurrentInstance(key, instance)
        } else {
            client.removeNotification(key, instance)
        }
    }
}


object NotificationMirrorAccess {
    fun granted(context: Context): Boolean = NotificationManagerCompat.getEnabledListenerPackages(context).contains(context.packageName)
    fun settingsIntent() = android.content.Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS)
}

/** Pure extraction and exclusion policy; never forwards actions, intents, media, or extras wholesale. */
internal object NotificationExtraction {
    private const val MAX_BODY_BYTES = 4096
    private const val MAX_LABEL = 256

    fun removedInstanceStillActive(removed: StatusBarNotification, active: Array<StatusBarNotification>) =
        active.any { it.key == removed.key && it.postTime == removed.postTime }

    /** Newest post time first; equal post times order by key so reconnect capture is deterministic. */
    fun <T> newestFirst(items: Iterable<T>, postTime: (T) -> Long, key: (T) -> String): List<T> =
        items.sortedWith(compareByDescending<T> { postTime(it) }.thenBy { key(it) })

    data class Captured(
        val key: String,
        val instance: String,
        val packageName: String,
        val appName: String,
        val title: String,
        val text: String,
        val category: String?,
        val postedAt: Long,
        val dismissible: Boolean,
        val appIconPngBase64: String?,
        val isSilent: Boolean,
        /** Only a boolean leaves the listener: the action and its intent never reach core. */
        val markReadSupported: Boolean,
    )

    fun extract(context: Context, sbn: StatusBarNotification, isSilent: Boolean = false): Captured? =
        extract(context, sbn, isSilent, null, false)

    fun extract(context: Context, sbn: StatusBarNotification, isSilent: Boolean, precomputedDefaultSms: String?, hasDefaultSms: Boolean): Captured? {
        val notification = sbn.notification ?: return null
        if (sbn.packageName == context.packageName || sbn.packageName == (if (hasDefaultSms) precomputedDefaultSms else defaultSmsPackage(context))) return null
        if (sbn.isOngoing || (notification.flags and Notification.FLAG_GROUP_SUMMARY) != 0) return null
        val extras = notification.extras ?: return null
        if (extras.getBoolean(Notification.EXTRA_PROGRESS_INDETERMINATE) || extras.getInt(Notification.EXTRA_PROGRESS_MAX, 0) > 0) return null
        val rawTitle = extras.getCharSequence(Notification.EXTRA_TITLE).safeText(512)
        val rawText = sequenceOf(Notification.EXTRA_BIG_TEXT, Notification.EXTRA_TEXT, Notification.EXTRA_SUB_TEXT)
            .map { extras.getCharSequence(it).safeText(MAX_BODY_BYTES) }.firstOrNull { it.isNotEmpty() }.orEmpty()
        val title = utf8Truncate(rawTitle, MAX_BODY_BYTES)
        val text = utf8Truncate(rawText, MAX_BODY_BYTES - title.toByteArray(Charsets.UTF_8).size)
        if (title.isEmpty() && text.isEmpty()) return null
        val metadata = NotificationAppMetadata.resolve(context.packageManager, sbn.packageName)
        val label = metadata?.label ?: utf8Truncate(sbn.packageName, MAX_LABEL)
        // Android's key plus post time distinguishes ordinary remove/repost lifetimes where possible.
        val markReadSupported = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
            PhoneReadMatcher.markReadAction(PhoneReadMatcher.facts(sbn)) != null
        return Captured(sbn.key, "${sbn.key}:${sbn.postTime}", sbn.packageName, label, title, text,
            notification.category, sbn.postTime, sbn.isClearable, metadata?.iconPngBase64, isSilent, markReadSupported)
    }

    private fun defaultSmsPackage(context: Context): String? = try { android.provider.Telephony.Sms.getDefaultSmsPackage(context) } catch (_: Exception) { null }
    private fun CharSequence?.safeText(max: Int): String = utf8Truncate(this?.toString()?.trim().orEmpty(), max)
    internal fun utf8Truncate(value: String, maxBytes: Int): String {
        val output = StringBuilder(); var used = 0; var index = 0
        while (index < value.length) {
            val c = value[index]
            if (c.isHighSurrogate() && (index + 1 == value.length || !value[index + 1].isLowSurrogate())) { index++; continue }
            if (c.isLowSurrogate()) { index++; continue }
            val point = Character.codePointAt(value, index)
            val bytes = when { point <= 0x7F -> 1; point <= 0x7FF -> 2; point <= 0xFFFF -> 3; else -> 4 }
            if (used + bytes > maxBytes) break
            output.appendCodePoint(point); used += bytes; index += Character.charCount(point)
        }
        return output.toString()
    }
}

/** User-granted listener; a short in-memory coalescer prevents update storms reaching durable core storage. */
class NotificationMirrorService : NotificationListenerService() {
    private val worker by lazy { HandlerThread("peppy-notification-listener").apply { start() } }
    private val handler by lazy { Handler(worker.looper) }
    private val pending = ConcurrentHashMap<String, NotificationExtraction.Captured>()
    private val callbacks = ConcurrentHashMap<String, Runnable>()
    private val observed = ConcurrentHashMap<String, ObservedNotificationApp>()
    @Volatile private var phoneReadCallback: Runnable? = null
    @Volatile private var phoneReadNotificationMemo: Set<PhoneReadNotificationInstance>? = null

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        handler.post { capturePosted(sbn, null) }
    }

    override fun onNotificationPosted(sbn: StatusBarNotification, rankingMap: RankingMap) {
        handler.post { capturePosted(sbn, rankingMap) }
    }

    private fun capturePosted(sbn: StatusBarNotification, rankingMap: RankingMap?) {
        // Default-SMS notifications remain excluded from mirroring, but can wake the separate
        // local effect runner. This runs on the listener handler, never the main thread.
        val hasDefaultSms = phoneReadPendingHint
        val smsPackage = if (hasDefaultSms) defaultSmsPackage() else null
        if (hasDefaultSms && sbn.packageName == smsPackage) schedulePhoneReads()
        val capture = NotificationExtraction.extract(applicationContext, sbn, isSilent(sbn, rankingMap), smsPackage, hasDefaultSms) ?: return
        observed[capture.packageName] = ObservedNotificationApp(capture.packageName, capture.appName)
        if (!permitted(capture.isSilent)) return
        enqueueCapture(capture)
    }

    private fun enqueueCapture(capture: NotificationExtraction.Captured) {
        pending[capture.key] = capture
        callbacks.remove(capture.key)?.let(handler::removeCallbacks)
        Runnable { capturePending(capture.key, capture.instance) }.also { callbacks[capture.key] = it; handler.postDelayed(it, COALESCE_MS) }
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        handler.post { captureRemoved(sbn) }
    }

    private fun captureRemoved(sbn: StatusBarNotification) {
        val key = sbn.key
        if (!NotificationReconciliation.shouldRemoveAbsentSnapshot(key)) return
        val instance = "${key}:${sbn.postTime}"
        // A delayed removal callback must not retire a repost that is currently active.
        val active = try { activeNotifications ?: return } catch (_: SecurityException) { return }
        if (NotificationExtraction.removedInstanceStillActive(sbn, active)) return
        val pendingCapture = pending[key]?.takeIf { it.instance == instance }
        if (pendingCapture != null) pending.remove(key, pendingCapture)
        callbacks[key]?.takeIf { pendingCapture != null }?.let {
            callbacks.remove(key, it)
            handler.removeCallbacks(it)
        }
        // A repost with the same key must retire only the old core lifetime. A gateway pass is
        // requested only when core actually enqueued a removal for this lifetime.
        val session = NativeGateway.session(applicationContext) ?: return
        val enqueued = try {
            NotificationRemovalExecutor.remove(session.client, key, instance, active.associate { it.key to "${it.key}:${it.postTime}" })
        } catch (_: MobileBindingsException) { return }
        if (enqueued) GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.NOTIFICATION_REMOVED)
        // Default-SMS notifications have no core row, so without this their removal would not reach the phone-read phase.
        else if (phoneReadPendingHint && sbn.packageName == defaultSmsPackage()) schedulePhoneReads()
    }

    private fun capturePending(key: String, instance: String) {
        val capture = pending[key]?.takeIf { it.instance == instance } ?: return
        pending.remove(key, capture); callbacks.remove(key)
        if (connected !== this) return
        val active = try { activeNotifications ?: return } catch (_: SecurityException) { return }
        if (active.none { it.key == key && "${it.key}:${it.postTime}" == instance }) return
        val session = permittedSession(capture.isSilent) ?: return
        try {
            val outcome = session.client.captureNotification(NativeNotificationCapture(
                capture.key, capture.instance, capture.packageName, capture.appName, capture.title, capture.text,
                capture.category, capture.postedAt, capture.dismissible, capture.appIconPngBase64, capture.markReadSupported,
            ))
            if (outcome == NativeNotificationCaptureOutcome.CAPTURED) GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.NOTIFICATION_LISTENER)
        } catch (_: MobileBindingsException) {
            // Core rejects duplicates/locked/filtered input without a host-side plaintext retry queue.
        }
    }

    private fun permitted(isSilent: Boolean): Boolean = permittedSession(isSilent) != null

    private fun permittedSession(isSilent: Boolean): GatewaySession? {
        if (connected !== this) return null
        // This calls Rust at effect time with the listener, Wi-Fi transport, and RankingMap facts.
        if (GatewayPolicyHost(this).decision(notificationIsSilent = isSilent)?.captureNotification != true) return null
        return NativeGateway.session(applicationContext)
    }

    private fun defaultSmsPackage(): String? = try { android.provider.Telephony.Sms.getDefaultSmsPackage(this) } catch (_: Exception) { null }

    private fun schedulePhoneReads() {
        phoneReadCallback?.let(handler::removeCallbacks)
        Runnable { phoneReadCallback = null; runPhoneReadsNow(notificationTriggered = true) }.also {
            phoneReadCallback = it
            handler.postDelayed(it, COALESCE_MS)
        }
    }

    private fun runPhoneReadsNow(notificationTriggered: Boolean = false) {
        if (!notificationTriggered) phoneReadNotificationMemo = null
        if (connected !== this || !NotificationMirrorAccess.granted(this)) return
        val notificationSet = if (notificationTriggered) phoneReadNotificationSet() else null
        if (notificationTriggered && notificationSet != null && phoneReadNotificationMemo == notificationSet) {
            PhoneReadDiagnostics.pass(PhoneReadDiagnostics.SKIPPED_UNCHANGED, PhoneReadDiagnostics.Counters())
            return
        }
        val session = NativeGateway.session(applicationContext) ?: return
        try {
            val counters = PhoneReadDiagnostics.Counters()
            val run = PhoneReadEffects(
                applicationContext,
                NativePhoneReadCore(applicationContext, session.client),
                AndroidPhoneReadProvider(applicationContext, counters),
                AndroidPhoneReadNotifications(this),
                counters = counters,
            ).run()
            phoneReadPendingHint = run.pending
            phoneReadNotificationMemo = PhoneReadNotificationMemo.next(notificationSet, run)
        } catch (_: RuntimeException) {
            // Provider/notification adapters and native calls are fail-closed; retain the wake hint.
            phoneReadPendingHint = true
            phoneReadNotificationMemo = null
        }
    }

    private fun phoneReadNotificationSet(): Set<PhoneReadNotificationInstance>? {
        val packageName = defaultSmsPackage() ?: return null
        val active = try { activeNotifications ?: return null } catch (_: SecurityException) { return null }
        return active.filter { it.packageName == packageName }.mapTo(mutableSetOf()) {
            PhoneReadNotificationInstance(it.key, it.postTime)
        }
    }

    internal fun observedApps(): List<ObservedNotificationApp> = observed.values.sortedBy { it.label.lowercase() }

    internal fun currentNotifications(): Array<StatusBarNotification>? = try { activeNotifications } catch (_: SecurityException) { null }

    internal fun applyDismissals(): Int {
        if (!NotificationMirrorAccess.granted(this)) return 0
        val session = NativeGateway.session(applicationContext) ?: return 0
        if (!dismissalPermitted()) return 0
        var completed = 0
        val active = try { activeNotifications ?: return 0 } catch (_: SecurityException) { return 0 }
        val activeByKey = LinkedHashMap<String, StatusBarNotification>(active.size)
        for (sbn in active) activeByKey.putIfAbsent(sbn.key, sbn)
        for (dismissal in try { session.client.pendingNotificationDismissals(50uL) } catch (_: MobileBindingsException) { return 0 }) {
            val current = activeByKey[dismissal.target.notificationKey]
            if (current == null || "${current.key}:${current.postTime}" != dismissal.instance) continue
            if (!current.isClearable) continue
            // Fresh policy per effect: a switch-off mid-batch stops further OS effects and acks.
            if (!dismissalPermitted()) return completed
            try {
                cancelNotification(current.key)
                session.client.completeNotificationDismissal(dismissal.id)
                completed++
            } catch (_: SecurityException) { return completed } catch (_: MobileBindingsException) { return completed }
        }
        if (SyncDiagnostics.enabled) BackgroundDiagnostics.notification(active.size, reconciled = 0, dismissed = completed)
        return completed
    }

    /** Rust-owned master, Wi-Fi, and access policy; fails closed when the decision is unavailable. */
    private fun dismissalPermitted(): Boolean =
        GatewayPolicyHost(this).decision(notificationIsSilent = false)?.captureNotification == true

    internal fun applyMarkReads(): Int {
        if (!NotificationMirrorAccess.granted(this)) return 0
        val session = NativeGateway.session(applicationContext) ?: return 0
        if (!markReadPermitted()) return 0
        return NotificationMarkReadEffects(
            core = NativeNotificationMarkReadCore(session.client),
            notifications = AndroidNotificationMarkReadNotifications(this),
            permitted = { markReadPermitted() },
        ).run()
    }

    /** Core-owned decision for Mark as read; checked before each request so a switch-off stops the batch. */
    private fun markReadPermitted(): Boolean =
        GatewayPolicyHost(this).decision(notificationIsSilent = false)?.applyNotificationMarkRead == true

    private fun clearPending() {
        pending.clear(); callbacks.values.forEach(handler::removeCallbacks); callbacks.clear()
        phoneReadCallback?.let(handler::removeCallbacks); phoneReadCallback = null
        phoneReadNotificationMemo = null
    }
    override fun onDestroy() { if (connected === this) { connected = null; phoneReadPendingHint = false }; clearPending(); worker.quitSafely(); super.onDestroy() }

    companion object {
        private const val COALESCE_MS = 2_000L
        @Volatile private var connected: NotificationMirrorService? = null
        @Volatile private var phoneReadPendingHint = false
        fun runPendingDismissals(): Int = connected?.applyDismissals() ?: 0
        fun runPendingMarkReads(): Int = connected?.applyMarkReads() ?: 0
        fun runPhoneReads() {
            val service = connected ?: return
            service.handler.post {
                if (connected === service) service.runPhoneReadsNow()
            }
        }
        fun observedApps(): List<ObservedNotificationApp> = connected?.observedApps().orEmpty()
        fun reconcile() { connected?.reconcile() }
        fun clearPendingCaptures() { connected?.clearPending() }
        fun captureTest(context: Context): NotificationTestCaptureResult {
            val host = GatewayPolicyHost(context)
            val permitted = host.decision(notificationIsSilent = false)?.captureNotification == true
            return NotificationTestCapture.capture(
                client = NativeGateway.session(context)?.client,
                permitted = permitted,
                enqueue = { GatewayWork.enqueueUrgent(context, GatewayEnqueueCause.SETTINGS) },
            )
        }
    }

    private fun reconcile() {
        handler.post {
            if (connected !== this) return@post
            // Reconciliation includes removals, so it must observe the same effect-time Wi-Fi
            // and master policy as capture rather than emitting traffic while disabled.
            val policy = GatewayPolicyHost(this)
            if (policy.decision(notificationIsSilent = false)?.captureNotification != true) return@post
            val silentPermitted = policy.decision(notificationIsSilent = true)?.captureNotification == true
            val active = try { activeNotifications ?: return@post } catch (_: SecurityException) { return@post }
            val session = NativeGateway.session(applicationContext) ?: return@post
            val rankings = currentRanking
            val hasDefaultSms = phoneReadPendingHint
            val smsPackage = if (hasDefaultSms) defaultSmsPackage() else null
            val captures = NotificationExtraction.newestFirst(active.asList(), { it.postTime }, { it.key }).mapNotNull { notification ->
                if (hasDefaultSms && notification.packageName == smsPackage) schedulePhoneReads()
                NotificationExtraction.extract(applicationContext, notification, isSilent(notification, rankings), smsPackage, hasDefaultSms)
                    ?.also { observed[it.packageName] = ObservedNotificationApp(it.packageName, it.appName) }
                    ?.takeIf { !it.isSilent || silentPermitted }
            }
            val eligibleKeys = captures.map { it.key }.toSet()
            try {
                val source = session.client.notificationSourceDeviceId()
                val absent = session.client.notificationSnapshot().notifications.filter {
                    it.target.sourceDeviceId == source && it.target.notificationKey !in eligibleKeys &&
                        NotificationReconciliation.shouldRemoveAbsentSnapshot(it.target.notificationKey)
                }
                absent.forEach { session.client.removeNotification(it.target.notificationKey, "reconcile") }
                if (absent.isNotEmpty()) GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.NOTIFICATION_RECONCILE)
                if (SyncDiagnostics.enabled) BackgroundDiagnostics.notification(active.size, reconciled = absent.size, dismissed = 0)
            } catch (_: MobileBindingsException) { return@post }
            captures.forEach(::enqueueCapture)
        }
    }

    private fun isSilent(sbn: StatusBarNotification, rankings: RankingMap?): Boolean {
        val ranking = Ranking()
        return rankings?.getRanking(sbn.key, ranking) == true && ranking.importance <= NotificationManager.IMPORTANCE_LOW
    }
    override fun onListenerDisconnected() { clearPending(); connected = null; phoneReadPendingHint = false; super.onListenerDisconnected() }
    override fun onListenerConnected() { connected = this; super.onListenerConnected(); reconcile() }
}

internal data class PhoneReadNotificationInstance(val key: String, val postTime: Long)

internal object PhoneReadNotificationMemo {
    fun next(
        notifications: Set<PhoneReadNotificationInstance>?,
        run: PhoneReadRun,
    ): Set<PhoneReadNotificationInstance>? =
        notifications?.takeIf { run.evaluatedNotifications && !run.acted }
}
