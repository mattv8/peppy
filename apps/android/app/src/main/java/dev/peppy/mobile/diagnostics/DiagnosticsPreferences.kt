package dev.peppy.mobile.diagnostics

import android.content.Context

internal open class DiagnosticsPreferences(context: Context) {
    private val preferences = context.getSharedPreferences("diagnostics", Context.MODE_PRIVATE)

    /** A legacy disabled marker contradicts any stored stream binding. */
    open fun legacyAllowsAutoShare(): Boolean = !preferences.contains(ENABLED) || preferences.getBoolean(ENABLED, false)

    open fun autoShareStreamId(): String? = preferences.getString(AUTO_SHARE_STREAM_ID, null)

    open fun removalPending(): Boolean = preferences.getBoolean(REMOVAL_PENDING, false)

    open fun setRemovalPending(pending: Boolean): Boolean =
        preferences.edit().putBoolean(REMOVAL_PENDING, pending).commit()

    /** The binding proves consent; remove the obsolete recording preference on every transition. */
    open fun commitAutoShareState(streamId: String?): Boolean {
        if (streamId == null && !preferences.contains(ENABLED) && !preferences.contains(AUTO_SHARE_STREAM_ID)) return true
        val editor = preferences.edit().remove(ENABLED)
        if (streamId == null) editor.remove(AUTO_SHARE_STREAM_ID) else editor.putString(AUTO_SHARE_STREAM_ID, streamId)
        return editor.commit()
    }

    private companion object {
        const val ENABLED = "enabled"
        const val AUTO_SHARE_STREAM_ID = "auto_share_stream_id"
        const val REMOVAL_PENDING = "device_removal_pending"
    }
}
