package dev.peppy.mobile.diagnostics

import org.junit.Assert.assertEquals
import org.junit.Test

class SessionStartRecordTest {
    private val commit = "0123456789abcdef0123456789abcdef01234567"

    @Test fun sessionStartCarriesInjectedBuildIdentityAndClocks() {
        val line = SessionStartRecord(
            linkIncluded = { true },
            versionCode = { 4242 },
            sourceCommit = { commit },
            sourceDirtyState = { "true" },
            distribution = { "play" },
            nativeProfile = { "release" },
            session = { 7L },
            elapsedMs = { 1234L },
            wallClockMs = { 1_700_000_000_123L },
            uptimeMs = { 5678L },
        ).line()

        assertEquals(
            "event=31 session=7 timestamp_ms=1234 trace=0 68=4242 69=${"0123456789ab".toLong(16)} 70=1 71=2 72=2 73=1 74=1700000000123 75=5678",
            line,
        )
    }

    @Test fun sessionStartEmitsOnlyBuildAndClockFields() {
        val line = SessionStartRecord(session = { 1L }, elapsedMs = { 2L }, wallClockMs = { 3L }, uptimeMs = { 4L }).line()

        val codes = line.split(' ').drop(4).map { it.substringBefore('=').toLong() }
        assertEquals((68L..75L).toList(), codes)
    }

    @Test fun linkIncludedReportsZeroWhenTheCheckFails() {
        val line = SessionStartRecord(linkIncluded = { error("link unavailable") }, session = { 1L }, elapsedMs = { 2L }, wallClockMs = { 3L }, uptimeMs = { 4L }).line()

        assertEquals("0", line.substringAfter(" 73=").substringBefore(' '))
    }

    @Test fun sourceCommitPrefixIsTheFirstTwelveHexDigitsOrZero() {
        assertEquals("0123456789ab".toLong(16), SessionStartRecord.sourceCommitPrefix(commit))
        assertEquals(0L, SessionStartRecord.sourceCommitPrefix("unknown"))
        assertEquals(0L, SessionStartRecord.sourceCommitPrefix("0123456789ag"))
        assertEquals(0L, SessionStartRecord.sourceCommitPrefix("abc"))
    }

    @Test fun enumeratedBuildCodesMatchTheFixedTable() {
        assertEquals(0L, SessionStartRecord.sourceDirtyCode("false"))
        assertEquals(1L, SessionStartRecord.sourceDirtyCode("true"))
        assertEquals(2L, SessionStartRecord.sourceDirtyCode("unknown"))
        assertEquals(1L, SessionStartRecord.distributionCode("direct"))
        assertEquals(2L, SessionStartRecord.distributionCode("play"))
        assertEquals(0L, SessionStartRecord.distributionCode("sideload"))
        assertEquals(1L, SessionStartRecord.nativeProfileCode("debug"))
        assertEquals(2L, SessionStartRecord.nativeProfileCode("release"))
        assertEquals(0L, SessionStartRecord.nativeProfileCode("unknown"))
    }
}
