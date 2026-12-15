package dev.peppy.mobile.diagnostics

import android.content.Context

internal open class DiagnosticsPreferences(context: Context) {
    private val preferences = context.getSharedPreferences("diagnostics", Context.MODE_PRIVATE)

    open fun enabled(): Boolean = preferences.getBoolean(ENABLED, false)

    open fun setEnabled(enabled: Boolean) {
        preferences.edit().putBoolean(ENABLED, enabled).apply()
    }

    open fun autoShareStreamId(): String? = preferences.getString(AUTO_SHARE_STREAM_ID, null)

    open fun hasStoredState(): Boolean = preferences.contains(ENABLED) || preferences.contains(AUTO_SHARE_STREAM_ID)

    /**
     * Synchronously writes Verbose and Auto-share stream binding together. Writes nothing when turning Auto-share off
     * and no state is stored, so an untouched install keeps zero footprint.
     */
    open fun commitAutoShareState(enabled: Boolean, streamId: String?): Boolean {
        if (!enabled && streamId == null && !hasStoredState()) return true
        val editor = preferences.edit().putBoolean(ENABLED, enabled)
        if (streamId == null) editor.remove(AUTO_SHARE_STREAM_ID) else editor.putString(AUTO_SHARE_STREAM_ID, streamId)
        return editor.commit()
    }

    private companion object {
        const val ENABLED = "enabled"
        const val AUTO_SHARE_STREAM_ID = "auto_share_stream_id"
    }
}
