package dev.peppy.mobile

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.IBinder
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import dev.peppy.mobile.diagnostics.BackgroundDiagnostics
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.gateway.GatewayHttp
import dev.peppy.mobile.gateway.GatewaySession
import dev.peppy.mobile.gateway.NativeGateway
import java.security.MessageDigest
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import okhttp3.OkHttpClient
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject

internal object RemoteMessagingProtocol {
    /** The server permits roughly 1 MiB replay frames. Hints never acknowledge those frames. */
    const val MAX_FRAME_BYTES = 1_100_000
    private const val SMALL_FRAME_BYTES = 64 * 1024
    private const val LARGE_FRAME_PREFIX_CHARS = 4 * 1024
    private val LARGE_EVENT = Regex(""""type"\s*:\s*"event"""")

    private val KEEPALIVE_INTERVAL_RANGE_MS = 5_000L..600_000L

    data class Keepalive(val intervalMs: Long, val peers: Boolean)
    internal data class ParsedFrame(val type: String, val keepalive: Keepalive? = null, val ownEvent: Boolean = false)

    private fun exceedsUtf8Limit(value: String, limit: Int): Boolean =
        value.length > limit / 3 && value.toByteArray(Charsets.UTF_8).size > limit

    internal fun parseFrame(frame: String, ownDeviceId: String): ParsedFrame? {
        if (exceedsUtf8Limit(frame, MAX_FRAME_BYTES)) return null
        if (exceedsUtf8Limit(frame, SMALL_FRAME_BYTES)) {
            return if (LARGE_EVENT.containsMatchIn(frame.take(LARGE_FRAME_PREFIX_CHARS))) ParsedFrame("event") else null
        }
        return try {
            val json = JSONObject(frame)
            val type = json.optString("type").takeIf { it.isNotEmpty() } ?: return null
            val keepalive = when (type) {
                "ready" -> json.optJSONObject("keepalive")?.let(::parseKeepalive)
                "keepalive" -> parseKeepalive(json)
                else -> null
            }
            val ownEvent = type == "event" && ownDeviceId.isNotBlank() &&
                json.optJSONObject("envelope")?.optString("producer_device_id")?.equals(ownDeviceId, ignoreCase = true) == true
            ParsedFrame(type, keepalive, ownEvent)
        } catch (_: Exception) {
            null
        }
    }

    fun hello(cursor: String): String = JSONObject().put("protocol_version", 1).put("resume_cursor", cursor).put("keepalive", "adaptive").toString()
    fun keepalive(frame: String): Keepalive? {
        if (exceedsUtf8Limit(frame, SMALL_FRAME_BYTES)) return null
        return try {
            val json = JSONObject(frame)
            when (json.optString("type")) {
                "ready" -> json.optJSONObject("keepalive")?.let(::parseKeepalive)
                "keepalive" -> parseKeepalive(json)
                else -> null
            }
        } catch (_: Exception) {
            null
        }
    }
    private fun parseKeepalive(json: JSONObject): Keepalive? {
        val intervalMs = (json.opt("interval_ms") as? Number)?.toLong() ?: return null
        val peers = json.opt("peers") as? Boolean ?: return null
        return Keepalive(intervalMs, peers).takeIf { intervalMs in KEEPALIVE_INTERVAL_RANGE_MS }
    }
    fun frameType(frame: String): String? {
        if (exceedsUtf8Limit(frame, MAX_FRAME_BYTES)) return null
        if (!exceedsUtf8Limit(frame, SMALL_FRAME_BYTES)) return try {
            JSONObject(frame).optString("type").takeIf { it.isNotEmpty() }
        } catch (_: Exception) {
            null
        }
        // Replay bodies may be near 1 MiB. They never need parsing here; only a server event hint
        // is useful, and the tagged envelope is emitted before its encrypted body.
        return if (LARGE_EVENT.containsMatchIn(frame.take(LARGE_FRAME_PREFIX_CHARS))) "event" else null
    }
    fun isOwnEvent(frame: String, deviceId: String): Boolean {
        if (deviceId.isBlank() || exceedsUtf8Limit(frame, SMALL_FRAME_BYTES)) return false
        return try {
            val event = JSONObject(frame)
            event.optString("type") == "event" && event.optJSONObject("envelope")
                ?.optString("producer_device_id")?.equals(deviceId, ignoreCase = true) == true
        } catch (_: Exception) {
            false
        }
    }
    fun shouldSync(frame: String): Boolean = frameType(frame) in setOf("ready", "event", "resync_required")
}

internal object RemoteMessagingBackoff {
    fun delayMs(attempt: Int, jitter: Double): Long {
        val base = minOf(30_000L, 1_000L shl attempt.coerceIn(0, 5))
        return (base * (1.0 + jitter.coerceIn(0.0, 0.5))).toLong()
    }
}

internal object RemoteMessagingLiveness {
    const val HANDSHAKE_SILENCE_MS = 30_000L
    private const val UNKNOWN_CHECK_MS = 10_000L

    fun silenceLimitMs(keepalive: RemoteMessagingProtocol.Keepalive?): Long =
        keepalive?.let { 2 * it.intervalMs + 10_000L } ?: HANDSHAKE_SILENCE_MS
    fun checkEveryMs(keepalive: RemoteMessagingProtocol.Keepalive?): Long = keepalive?.intervalMs ?: UNKNOWN_CHECK_MS
    fun isStale(lastInboundElapsedMs: Long, nowElapsedMs: Long, keepalive: RemoteMessagingProtocol.Keepalive?): Boolean =
        nowElapsedMs - lastInboundElapsedMs >= silenceLimitMs(keepalive)
    /** The wait before the next check: one cadence, or less when the silence limit ends sooner. */
    fun nextCheckDelayMs(lastInboundElapsedMs: Long, nowElapsedMs: Long, keepalive: RemoteMessagingProtocol.Keepalive?): Long =
        minOf(checkEveryMs(keepalive), lastInboundElapsedMs + silenceLimitMs(keepalive) - nowElapsedMs).coerceAtLeast(1L)
}

/** Reports `false` only after the socket has said so for [graceMs]; a flap inside the grace keeps the previous value. */
internal class PeerPresenceGate(private val graceMs: Long = PEERS_ABSENT_GRACE_MS) {
    private var raw: Boolean? = null
    private var falseSinceElapsedMs: Long? = null
    private var settledBeforeFalse: Boolean? = null

    fun onKeepalive(peers: Boolean, nowElapsedMs: Long) {
        if (peers) {
            raw = true
            falseSinceElapsedMs = null
            return
        }
        if (raw == false) return
        settledBeforeFalse = if (raw == true) true else null
        raw = false
        falseSinceElapsedMs = nowElapsedMs
    }

    fun reset() {
        raw = null
        falseSinceElapsedMs = null
        settledBeforeFalse = null
    }

    fun value(nowElapsedMs: Long): Boolean? {
        if (raw != false) return raw
        val since = falseSinceElapsedMs ?: return null
        return if (nowElapsedMs - since >= graceMs) false else settledBeforeFalse
    }

    fun remainingGraceMs(nowElapsedMs: Long): Long? {
        if (raw != false) return null
        val since = falseSinceElapsedMs ?: return null
        return (since + graceMs - nowElapsedMs).takeIf { it > 0 }
    }

    companion object {
        const val PEERS_ABSENT_GRACE_MS = 60_000L
    }
}

internal enum class RemoteMessagingStatus { CONNECTED, RECONNECTING, LOCKED }

/** Generation fence shared by service callbacks and lifecycle teardown. */
internal class RemoteMessagingFence {
    private val stopped = AtomicBoolean(false)
    private val destroyed = AtomicBoolean(false)
    private val generation = AtomicLong(0)
    fun next(): Long = generation.incrementAndGet()
    fun stop() { stopped.set(true); generation.incrementAndGet() }
    fun start(): Long? {
        if (destroyed.get()) return null
        if (stopped.compareAndSet(true, false)) generation.incrementAndGet()
        return generation.get()
    }
    fun destroy() { destroyed.set(true); stop() }
    fun current() = generation.get()
    fun accepts(token: Long) = !stopped.get() && token == generation.get()
}

/** Runtime-only state: a process restart must never claim that an old socket remains connected. */
internal object RemoteMessagingRuntime {
    @Volatile private var current = RemoteMessagingStatus.LOCKED
    fun status() = current
    fun set(status: RemoteMessagingStatus) { current = status }

    @Volatile private var peers: Boolean? = null
    /** Called on the socket thread when [peersPresent] changes; it must not block. */
    @Volatile var peersListener: (() -> Unit)? = null
    /** Whether another non-Android device of the vault is connected. Null means unknown: behave as if one is. */
    fun peersPresent(): Boolean? = peers
    fun setPeersPresent(value: Boolean?) {
        if (peers == value) return
        peers = value
        peersListener?.invoke()
    }
}

internal object RemoteMessagingPreferences {
    private const val FILE = "peppy-remote-messaging"
    private const val ENABLED = "enabled.v1"
    fun enabled(context: Context) = context.getSharedPreferences(FILE, 0).getBoolean(ENABLED, true)
    fun setEnabled(context: Context, enabled: Boolean) = context.getSharedPreferences(FILE, 0).edit().putBoolean(ENABLED, enabled).apply()

    private const val KEEPALIVE_ORIGIN = "keepalive.adaptive.origin.v1"
    /** The server origin that last answered with adaptive keepalive; one origin at a time. */
    fun adaptiveKeepalive(context: Context, origin: String) = context.getSharedPreferences(FILE, 0).getString(KEEPALIVE_ORIGIN, null) == origin
    fun setAdaptiveKeepalive(context: Context, origin: String, supported: Boolean) {
        val prefs = context.getSharedPreferences(FILE, 0)
        val edit = prefs.edit()
        if (supported) edit.putString(KEEPALIVE_ORIGIN, origin)
        else if (adaptiveKeepalive(context, origin)) edit.remove(KEEPALIVE_ORIGIN)
        edit.apply()
    }
}

/** A serialized hint transport. Durable replay and every carrier effect stay in [GatewaySyncWorker]. */
class RemoteMessagingService : Service() {
    private val dispatcher = Executors.newSingleThreadExecutor().asCoroutineDispatcher()
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private val client = OkHttpClient.Builder().pingInterval(25, TimeUnit.SECONDS).followRedirects(false).build()
    private val quietClient = client.newBuilder().pingInterval(0, TimeUnit.MILLISECONDS).build()
    private val fence = RemoteMessagingFence()
    private var socket: WebSocket? = null // accessed only on [dispatcher]
    private var activeIdentity: String? = null
    private var reconnects = 0
    private var connected = false
    private var reconnectJob: Job? = null
    private var quietConnection = false // adaptive keepalive: no OkHttp ping, liveness from inbound silence
    private var keepalive: RemoteMessagingProtocol.Keepalive? = null
    private var lastInboundElapsedMs = 0L
    private var watchdogJob: Job? = null
    private val peerGate = PeerPresenceGate()
    private var peersJob: Job? = null
    private var readyFrames = 0
    private var eventFrames = 0
    private var resyncFrames = 0
    private var otherFrames = 0
    private lateinit var connectivity: ConnectivityManager
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = serialized(fence.current()) { scheduleReconnect(fence.current()) }
        override fun onLost(network: Network) = serialized(fence.current()) { scheduleReconnect(fence.current()) }
    }

    override fun onCreate() {
        super.onCreate()
        connectivity = getSystemService(ConnectivityManager::class.java)
        connectivity.registerDefaultNetworkCallback(networkCallback)
        ensureChannel()
        updateStatus(RemoteMessagingStatus.RECONNECTING)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        scope.launch { fence.start()?.let { startIfEligible(it) } }
        return START_NOT_STICKY
    }

    private fun startIfEligible(startToken: Long) {
        if (!isCurrent(startToken)) return
        if (!RemoteMessagingPreferences.enabled(this)) return stopLocked()
        val session = NativeGateway.session(this) ?: return stopLocked()
        val identity = identity(session)
        if (identity == activeIdentity && socket != null) {
            // A wake may find a quiet socket that died silently during sleep; reconnect it at once.
            if (!quietConnection || !RemoteMessagingLiveness.isStale(lastInboundElapsedMs, SystemClock.elapsedRealtime(), keepalive)) return
            connected = false
            val token = fence.next()
            cancelSocket()
            connect(session, token)
            return
        }
        val token = fence.next()
        cancelSocket()
        activeIdentity = identity
        reconnects = 0
        connected = false
        connect(session, token)
    }

    private fun connect(session: GatewaySession, token: Long) {
        if (!isCurrent(token)) return
        reconnectJob?.cancel()
        reconnectJob = null
        cancelSocket()
        updateStatus(RemoteMessagingStatus.RECONNECTING)
        quietConnection = RemoteMessagingPreferences.adaptiveKeepalive(this, session.origin)
        keepalive = null
        lastInboundElapsedMs = SystemClock.elapsedRealtime()
        val webSocket = (if (quietConnection) quietClient else client)
            .newWebSocket(GatewayHttp(session.origin, session.bearerToken).webSocketRequest(), listener(session, token))
        socket = webSocket
        if (quietConnection) startWatchdog(webSocket, token)
    }

    private fun startWatchdog(webSocket: WebSocket, token: Long) {
        watchdogJob = scope.launch {
            while (true) {
                kotlinx.coroutines.delay(RemoteMessagingLiveness.nextCheckDelayMs(lastInboundElapsedMs, SystemClock.elapsedRealtime(), keepalive))
                if (!isCurrent(token) || socket !== webSocket) return@launch
                if (RemoteMessagingLiveness.isStale(lastInboundElapsedMs, SystemClock.elapsedRealtime(), keepalive)) return@launch scheduleReconnect(token)
            }
        }
    }

    private fun listener(session: GatewaySession, token: Long) = object : WebSocketListener() {
        override fun onOpen(webSocket: WebSocket, response: Response) = serialized(token, webSocket) {
            if (!webSocket.send(RemoteMessagingProtocol.hello(session.client.receiveCursor()))) scheduleReconnect(token)
        }

        override fun onMessage(webSocket: WebSocket, text: String) = serialized(token, webSocket) {
            lastInboundElapsedMs = SystemClock.elapsedRealtime()
            val parsed = RemoteMessagingProtocol.parseFrame(text, session.deviceId)
            when (parsed?.type) {
                "ready" -> {
                    val advertised = parsed.keepalive
                    if (advertised != null) {
                        RemoteMessagingPreferences.setAdaptiveKeepalive(this@RemoteMessagingService, session.origin, true)
                        keepalive = advertised
                        observePeers(advertised.peers)
                    } else {
                        RemoteMessagingPreferences.setAdaptiveKeepalive(this@RemoteMessagingService, session.origin, false)
                        peerGate.reset()
                        publishPeers()
                        if (quietConnection) {
                            // The server does not support adaptive keepalive: fall back to the pinging client at once.
                            recordFrame(SocketFrame.READY)
                            val downgradeToken = fence.next()
                            cancelSocket()
                            connect(session, downgradeToken)
                            return@serialized
                        }
                    }
                    if (!connected) {
                        recordFrame(SocketFrame.READY)
                        connected = true
                        reconnects = 0
                        updateStatus(RemoteMessagingStatus.CONNECTED)
                        GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.SOCKET_READY)
                    } else recordFrame(SocketFrame.READY)
                }
                "keepalive" -> {
                    recordFrame(SocketFrame.OTHER)
                    parsed.keepalive?.let {
                        keepalive = it
                        observePeers(it.peers)
                    }
                }
                "event" -> {
                    recordFrame(SocketFrame.EVENT)
                    if (!parsed.ownEvent) GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.SOCKET_EVENT)
                }
                "resync_required" -> {
                    recordFrame(SocketFrame.RESYNC)
                    GatewayWork.enqueueUrgent(applicationContext, GatewayEnqueueCause.SOCKET_RESYNC)
                }
                // A valid large replay is intentionally ignored as a hint: HTTP replay owns durable ingestion.
                else -> recordFrame(SocketFrame.OTHER)
            }
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = serialized(token, webSocket) {
            if (response?.code == 401 || response?.code == 403) stopLocked() else scheduleReconnect(token)
        }

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = serialized(token, webSocket) {
            if (code == 4401) stopLocked() else scheduleReconnect(token)
        }
    }

    private fun serialized(token: Long, callbackSocket: WebSocket? = null, action: () -> Unit) {
        scope.launch { if (isCurrent(token) && (callbackSocket == null || socket === callbackSocket)) action() }
    }

    private fun scheduleReconnect(token: Long) {
        if (!isCurrent(token)) return
        if (!RemoteMessagingPreferences.enabled(this) || NativeGateway.session(this) == null) return stopLocked()
        connected = false
        val reconnectToken = fence.next()
        cancelSocket()
        reconnectJob?.cancel()
        updateStatus(RemoteMessagingStatus.RECONNECTING)
        val attempt = reconnects++
        reconnectJob = scope.launch {
            kotlinx.coroutines.delay(RemoteMessagingBackoff.delayMs(attempt, Math.random() * 0.5))
            if (!isCurrent(reconnectToken)) return@launch
            val session = NativeGateway.session(applicationContext) ?: return@launch stopLocked()
            val currentIdentity = identity(session)
            if (currentIdentity != activeIdentity) {
                activeIdentity = currentIdentity
                reconnects = 0
                connect(session, fence.next())
            } else connect(session, reconnectToken)
        }
    }

    private fun observePeers(peers: Boolean) {
        peerGate.onKeepalive(peers, SystemClock.elapsedRealtime())
        publishPeers()
    }

    private fun publishPeers() {
        val now = SystemClock.elapsedRealtime()
        RemoteMessagingRuntime.setPeersPresent(peerGate.value(now))
        peersJob?.cancel()
        peersJob = null
        val remaining = peerGate.remainingGraceMs(now) ?: return
        peersJob = scope.launch {
            kotlinx.coroutines.delay(remaining)
            publishPeers()
        }
    }

    private fun resetPeers() {
        peerGate.reset()
        peersJob?.cancel()
        peersJob = null
        RemoteMessagingRuntime.setPeersPresent(null)
    }

    private fun isCurrent(token: Long) = fence.accepts(token)
    private fun cancelSocket() {
        watchdogJob?.cancel()
        watchdogJob = null
        socket?.cancel()
        socket = null
    }
    private fun stopLocked() {
        fence.stop()
        reconnectJob?.cancel()
        reconnectJob = null
        cancelSocket()
        connected = false
        resetPeers()
        updateStatus(RemoteMessagingStatus.LOCKED)
        stopSelf()
    }

    private fun updateStatus(status: RemoteMessagingStatus) {
        RemoteMessagingRuntime.set(status)
        if (SyncDiagnostics.enabled) {
            BackgroundDiagnostics.socket(
                status,
                reconnects,
                BackgroundDiagnostics.SocketFrameCounts(readyFrames, eventFrames, resyncFrames, otherFrames),
            )
        }
        startForeground(NOTIFICATION_ID, notification(status))
    }

    private enum class SocketFrame { READY, EVENT, RESYNC, OTHER }

    private fun recordFrame(frame: SocketFrame) {
        if (!SyncDiagnostics.enabled) return
        when (frame) {
            SocketFrame.READY -> readyFrames++
            SocketFrame.EVENT -> eventFrames++
            SocketFrame.RESYNC -> resyncFrames++
            SocketFrame.OTHER -> otherFrames++
        }
    }

    private fun ensureChannel() {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.peppy_remote_messaging_notif_channel_name), NotificationManager.IMPORTANCE_LOW).apply {
                description = getString(R.string.peppy_remote_messaging_notif_channel_desc)
            },
        )
    }

    private fun notification(status: RemoteMessagingStatus): Notification {
        val text = when (status) {
            RemoteMessagingStatus.CONNECTED -> getString(R.string.peppy_remote_messaging_notif_active)
            RemoteMessagingStatus.RECONNECTING -> getString(R.string.peppy_remote_messaging_notif_reconnecting)
            RemoteMessagingStatus.LOCKED -> getString(R.string.peppy_remote_messaging_notif_locked)
        }
        val intent = Intent(this, MainActivity::class.java).apply { if (status == RemoteMessagingStatus.LOCKED) action = ACTION_UNLOCK }
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.peppy_logo)
            .setContentTitle(getString(R.string.peppy_app_name))
            .setContentText(text)
            .setContentIntent(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
            .setOngoing(true)
            .build()
    }

    override fun onDestroy() {
        fence.destroy()
        connectivity.unregisterNetworkCallback(networkCallback)
        scope.launch {
            reconnectJob?.cancel()
            reconnectJob = null
            cancelSocket()
            connected = false
            resetPeers()
            RemoteMessagingRuntime.set(RemoteMessagingStatus.LOCKED)
            scope.cancel()
            dispatcher.close()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun identity(session: GatewaySession): String = "${session.origin}\n${session.deviceId}\n" +
        MessageDigest.getInstance("SHA-256").digest(session.bearerToken.toByteArray()).joinToString("") { "%02x".format(it) }

    companion object {
        const val ACTION_UNLOCK = "peppy.action.UNLOCK"
        private const val CHANNEL = "remote_messaging"
        private const val NOTIFICATION_ID = 91

        /**
         * Safe wake seam for callers on the main thread. It never opens native session state here:
         * the service checks the session on its serialized dispatcher and stops itself if locked or ineligible.
         */
        fun resumeOrEnqueue(context: Context, cause: GatewayEnqueueCause) {
            // A wake may be delivered while TCP looks open but can no longer carry data.
            GatewayWork.enqueueUrgent(context, cause)
            if (!RemoteMessagingPreferences.enabled(context)) return
            try {
                ContextCompat.startForegroundService(context, Intent(context, RemoteMessagingService::class.java))
            } catch (_: IllegalStateException) {
            } catch (_: SecurityException) {
            }
        }

        fun stop(context: Context) {
            RemoteMessagingRuntime.set(RemoteMessagingStatus.LOCKED)
            RemoteMessagingRuntime.setPeersPresent(null)
            context.stopService(Intent(context, RemoteMessagingService::class.java))
        }
    }
}

/** Remote-messaging is a boot-allowlisted Android 15+ FGS type; failure still falls back to sync. */
class RemoteMessagingBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        RemoteMessagingService.resumeOrEnqueue(context, GatewayEnqueueCause.BOOT)
    }
}
