package dev.peppy.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import dev.peppy.mobile.gateway.GatewayPolicyHost

/** Optional sideload hook for pending RCS read effects and for a continuing inbound read-marker sweep. */
object RcsReadWake {
    @Volatile
    var listener: (() -> Unit)? = null

    @Volatile
    var sweepPending: () -> Boolean = { false }

    /** Whether read sync may run now. The link service sets it; without an active service it is false. */
    @Volatile
    var permitted: () -> Boolean = { false }

    fun notifyPending() {
        listener?.invoke()
    }
}

/**
 * Both RCS read directions run only while phone reads are ingested and READ_SMS is granted, which keeps the
 * existing SMS state lines true. The permission is checked first, so a denied permission makes no policy call.
 * Callers evaluate it off the main thread.
 */
internal fun rcsReadSyncPermitted(context: Context): Boolean =
    ContextCompat.checkSelfPermission(context, Manifest.permission.READ_SMS) == PackageManager.PERMISSION_GRANTED &&
        GatewayPolicyHost(context).decision()?.ingestPhoneRead == true

/**
 * The gateway read phase wakes the host only when [gate] permits read sync and either core lists pending work or a
 * sweep continues. The gate runs first, so a closed gate makes no core lookup, which retires expired rows.
 */
internal fun rcsReadPhaseWakes(gate: () -> Boolean, pending: () -> Boolean, sweepPending: () -> Boolean, wake: () -> Unit) {
    if (!gate()) return
    if (pending() || sweepPending()) wake()
}
