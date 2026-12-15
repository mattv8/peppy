package dev.peppy.mobile.diagnostics

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.util.zip.GZIPInputStream

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class DiagnosticsOtlpSerializerTest {
    @Test fun duplicateFieldsRetainFirstPositionAndLastValue() {
        val payload = serializeBoundedGzipped(
            listOf("event=1 session=7 timestamp_ms=1 trace=1 6=1 4=2 6=3"),
            "1", null, null, "production", DiagnosticsOtlpKind.Continuous("stream"), 1,
        )
        val attributes = JSONObject(GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText())
            .getJSONArray("resourceLogs").getJSONObject(0).getJSONArray("scopeLogs").getJSONObject(0)
            .getJSONArray("logRecords").getJSONObject(0).getJSONArray("attributes")
        val fields = (0 until attributes.length()).map { attributes.getJSONObject(it) }
            .filter { it.getString("key").startsWith("peppy.field.") }
        assertEquals(listOf("peppy.field.duration_ms", "peppy.field.delay_ms"), fields.map { it.getString("key") })
        assertEquals("3", fields[0].getJSONObject("value").getString("intValue"))
    }

    @Test fun reportTruncationRetainsAnchorForSurvivingDetails() {
        val fields = (1..100).joinToString(" ") { "$it=9223372036854775807" }
        val records = List(1000) { "event=1 session=7 timestamp_ms=1100 trace=$it $fields" } +
            "event=31 session=7 timestamp_ms=1000 trace=0 74=5000"
        val payload = serializeBoundedGzipped(records, "1", null, null, "production",
            DiagnosticsOtlpKind.Report("PEPPY-23456789", DiagnosticReportCategory.SENDING), 1)
        assertTrue(payload.emittedEvents in 2 until records.size)
        val logs = JSONObject(GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText())
            .getJSONArray("resourceLogs").getJSONObject(0).getJSONArray("scopeLogs").getJSONObject(0)
            .getJSONArray("logRecords")
        val first = logs.getJSONObject(0).getJSONArray("attributes")
        val values = (0 until first.length()).associate { first.getJSONObject(it).let { item ->
            item.getString("key") to item.getJSONObject("value")
        } }
        assertEquals("5100", values.getValue("peppy.estimated_wall_clock_ms").getString("intValue"))
        assertTrue(logs.getJSONObject(logs.length() - 1).toString().contains("session_start"))
    }

    @Test fun ingestUrlRejectsControlsAndInvalidEscapes() {
        val invalid = listOf("", "http://example.com", "https://user:pass@example.com", "https://example.com?",
            "https://example.com#", "https://[::1]", "https://example.com:0", "https://example.com:65536",
            "https://example.com/a b", "https://example.com/%", "https://example.com/%2",
            "https://example.com/%GG", "https://example.com/%0a", "https://example.com/%7F",
            "https://example.com/%FF", "https://example.com/%C2%80", "https://example.com/\u009f")
        invalid.forEach { assertNull(it, parseDiagnosticsIngestUrl(it)) }
        assertNotNull(parseDiagnosticsIngestUrl("https://example.com:443/%C3%A9"))
        assertNotNull(parseDiagnosticsIngestUrl("https://127.0.0.1/path"))
    }

    @Test fun denseReportAndContinuousPayloadsAreStrictlyBounded() {
        val dense = "event=1 session=7 timestamp_ms=1100 trace=2 " +
            (1..100).joinToString(" ") { "$it=9223372036854775807" }
        val records = List(4000) { dense }
        val report = serializeBoundedGzipped(records, "1.0", null, null, "production",
            DiagnosticsOtlpKind.Report("PEPPY-23456789", DiagnosticReportCategory.SENDING), 123)
        assertTrue(GZIPInputStream(report.gzipBytes.inputStream()).readBytes().size < MAX_REPORT_BODY_BYTES)
        assertTrue(report.emittedEvents < records.size)
        val continuous = serializeBoundedGzipped(records, "1.0", null, null, "production",
            DiagnosticsOtlpKind.Continuous("stream-1"), 123)
        assertTrue(GZIPInputStream(continuous.gzipBytes.inputStream()).readBytes().size < MAX_REPORT_BODY_BYTES)
        assertTrue(continuous.consumedLines in 1 until records.size)
        assertEquals(continuous.consumedLines, continuous.emittedEvents)
    }

    @Test fun reportIdsUseTheRequestedAlphabet() {
        repeat(100) { assertTrue(generateReportId().matches(Regex("PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}"))) }
    }

    @Test fun serializesAnchoredRecordsAndOnlyFiveResourceAttributes() {
        val payload = serializeBoundedGzipped(
            listOf("schema=3", "event=1 session=7 timestamp_ms=1100 trace=2 6=-1",
                "event=31 session=7 timestamp_ms=1000 trace=0 74=5000 75=900",
                "event=1 session=8 timestamp_ms=1100 trace=1"),
            "1.0", null, null, "production",
            DiagnosticsOtlpKind.Report("PEPPY-23456789", DiagnosticReportCategory.SENDING), 123,
        )
        assertEquals(3, payload.emittedEvents)
        val json = JSONObject(GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText())
        val resourceLog = json.getJSONArray("resourceLogs").getJSONObject(0)
        assertEquals(5, resourceLog.getJSONObject("resource").getJSONArray("attributes").length())
        val logs = resourceLog.getJSONArray("scopeLogs").getJSONObject(0).getJSONArray("logRecords")
        val record = logs.getJSONObject(0)
        assertEquals("123", record.getString("timeUnixNano"))
        assertEquals("", record.getJSONObject("body").getString("stringValue"))
        val attributes = record.getJSONArray("attributes")
        val values = (0 until attributes.length()).associate {
            val item = attributes.getJSONObject(it)
            item.getString("key") to item.getJSONObject("value")
        }
        assertEquals("5100", values.getValue("peppy.estimated_wall_clock_ms").getString("intValue"))
        assertEquals("observer_hint", values.getValue("peppy.event_name").getString("stringValue"))
        assertEquals("-1", values.getValue("peppy.field.duration_ms").getString("intValue"))
        assertFalse(logs.getJSONObject(2).toString().contains("peppy.estimated_wall_clock_ms"))
    }

    @Test fun continuousReportUsesStreamAndNoCategory() {
        val payload = serializeBoundedGzipped(
            listOf("event=36 session=2 timestamp_ms=3 trace=4 99=5"),
            "1.0", "abcdef", "release", "development", DiagnosticsOtlpKind.Continuous("stream-1"), 1,
        )
        assertEquals(1, payload.emittedEvents)
        val json = JSONObject(GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText())
        val body = json.toString()
        assertTrue(body.contains("peppy.stream_id"))
        assertTrue(body.contains("peppy.field.waiting"))
        assertFalse(body.contains("peppy.category"))
        assertFalse(body.contains("peppy.report_id"))
    }

    @Test fun semverBuildMetadataIsSanitizedForOtlpAttributes() {
        val payload = serializeBoundedGzipped(
            listOf("event=1 session=7 timestamp_ms=1 trace=1"),
            "1.2.3+build.4", "abc+def", "release+x", "production", DiagnosticsOtlpKind.Continuous("stream-1"), 1,
        )
        assertEquals(1, payload.emittedEvents)
        val json = JSONObject(GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText())
        val attributes = json.getJSONArray("resourceLogs").getJSONObject(0)
            .getJSONArray("scopeLogs").getJSONObject(0)
            .getJSONArray("logRecords").getJSONObject(0)
            .getJSONArray("attributes")
        val values = (0 until attributes.length()).associate {
            val item = attributes.getJSONObject(it)
            item.getString("key") to item.getJSONObject("value").optString("stringValue")
        }
        assertEquals("1.2.3-build.4", values.getValue("peppy.app_version"))
        assertEquals("abc-def", values.getValue("peppy.source_commit"))
        assertEquals("release-x", values.getValue("peppy.native_profile"))
    }

    @Test fun slashesAreEscapedLikeAndroidJsonObject() {
        val payload = serializeBoundedGzipped(
            listOf("event=1 session=7 timestamp_ms=1 trace=1"),
            "dev/1.0", "main/abcdef", null, "production", DiagnosticsOtlpKind.Continuous("stream/1"), 1,
        )
        val raw = GZIPInputStream(payload.gzipBytes.inputStream()).bufferedReader().readText()
        assertTrue(raw.contains("\"dev\\/1.0\""))
        assertTrue(raw.contains("\"main\\/abcdef\""))
        assertTrue(raw.contains("\"stream\\/1\""))
        assertEquals(JSONObject(raw).toString(), raw)
    }
}
