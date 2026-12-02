package dev.peppy.mobile.diagnostics

import android.os.SystemClock
import dev.peppy.mobile.BuildConfig

/**
 * The build-identity record (`event=31`), written once per recording start and at the head of each summary file.
 * Numeric fields 68-75 only. Every source is injectable so tests do not depend on BuildConfig or system clocks.
 */
internal class SessionStartRecord(
    private val linkIncluded: () -> Boolean = { false },
    private val versionCode: () -> Int = { BuildConfig.VERSION_CODE },
    private val sourceCommit: () -> String = { BuildConfig.PEPPY_SOURCE_COMMIT },
    private val sourceDirtyState: () -> String = { BuildConfig.PEPPY_SOURCE_DIRTY_STATE },
    private val distribution: () -> String = { BuildConfig.PEPPY_DISTRIBUTION },
    private val nativeProfile: () -> String = { BuildConfig.PEPPY_NATIVE_PROFILE },
    private val session: () -> Long = SyncDiagnostics::currentSessionToken,
    private val elapsedMs: () -> Long = SystemClock::elapsedRealtime,
    private val wallClockMs: () -> Long = System::currentTimeMillis,
    private val uptimeMs: () -> Long = SystemClock::uptimeMillis,
) {
    fun line(): String {
        val fields = listOf(
            SyncTraceField.VERSION_CODE to versionCode().toLong(),
            SyncTraceField.SOURCE_COMMIT_PREFIX to sourceCommitPrefix(sourceCommit()),
            SyncTraceField.SOURCE_DIRTY to sourceDirtyCode(sourceDirtyState()),
            SyncTraceField.DISTRIBUTION to distributionCode(distribution()),
            SyncTraceField.NATIVE_PROFILE to nativeProfileCode(nativeProfile()),
            SyncTraceField.LINK_INCLUDED to if (linkIncludedOrFalse()) 1L else 0L,
            SyncTraceField.WALL_CLOCK_MS to wallClockMs(),
            SyncTraceField.UPTIME_MS to uptimeMs(),
        )
        return buildString {
            append("event=").append(SyncTraceEvent.SESSION_START.code)
            append(" session=").append(session())
            append(" timestamp_ms=").append(elapsedMs())
            append(" trace=0")
            fields.forEach { (field, value) -> append(' ').append(field.code).append('=').append(value) }
        }
    }

    private fun linkIncludedOrFalse(): Boolean = runCatching(linkIncluded).getOrDefault(false)

    companion object {
        /** The first 12 hex digits of the commit as a decimal Long; 0 when the commit does not start with 12 hex digits. */
        fun sourceCommitPrefix(commit: String): Long {
            val prefix = commit.take(COMMIT_PREFIX_DIGITS)
            return if (prefix.length == COMMIT_PREFIX_DIGITS && prefix.all { it.digitToIntOrNull(HEX_RADIX) != null }) prefix.toLong(HEX_RADIX) else 0L
        }

        fun sourceDirtyCode(state: String): Long = when (state) {
            "false" -> 0L
            "true" -> 1L
            else -> 2L
        }

        fun distributionCode(distribution: String): Long = when (distribution) {
            "direct" -> 1L
            "play" -> 2L
            else -> 0L
        }

        fun nativeProfileCode(profile: String): Long = when (profile) {
            "debug" -> 1L
            "release" -> 2L
            else -> 0L
        }

        private const val COMMIT_PREFIX_DIGITS = 12
        private const val HEX_RADIX = 16
    }
}
