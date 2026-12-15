package dev.peppy.mobile.diagnostics

import java.io.ByteArrayOutputStream
import java.io.OutputStream
import java.math.BigInteger
import java.security.SecureRandom
import java.util.Locale
import java.util.zip.GZIPOutputStream

internal fun generateReportId(random: SecureRandom = SecureRandom()): String {
    val alphabet = "23456789ABCDEFGHJKLMNPQRSTUVWXYZ"
    return "PEPPY-" + (1..8).map { alphabet[random.nextInt(alphabet.length)] }.joinToString("")
}

internal enum class DiagnosticReportCategory(val wireName: String) {
    SENDING("sending"), RECEIVING("receiving"), RCS_LINK("rcs_link"), TYPING("typing"),
    CONTACTS("contacts"), NOTIFICATIONS("notifications"), SYNC_PERFORMANCE("sync_performance"), OTHER("other"),
}

internal sealed interface DiagnosticsOtlpKind {
    data class Report(val reportId: String, val category: DiagnosticReportCategory) : DiagnosticsOtlpKind
    data class Continuous(val streamId: String) : DiagnosticsOtlpKind
}

private val EVENT_NAMES = SyncTraceEvent.values().associate { it.code to it.name.lowercase(Locale.ROOT) }
private val FIELD_NAMES = SyncTraceField.values().associate { it.code to "peppy.field.${it.name.lowercase(Locale.ROOT)}" }
private val OTLP_ATTRIBUTE_VALUE = Regex("[A-Za-z0-9_.:/-]{1,64}")
private val OTLP_UNSAFE_CHARACTERS = Regex("[^A-Za-z0-9_.:/-]")

private class OtlpRecord(
    val event: Long,
    val session: String,
    val timestamp: ULong,
    val trace: ULong,
    val fieldCodes: LongArray,
    val fieldValues: LongArray,
    val hasWallClockField: Boolean,
    val wallClockFieldValue: Long,
)

private fun parseRecord(line: String): OtlpRecord? {
    if (!DiagnosticsLog.RECORD_PATTERN.matches(line)) return null
    val parts = line.split(' ')
    val event = parts[0].substringAfter('=').toLongOrNull() ?: return null
    val session = parts[1].substringAfter('=').toULongOrNull()?.toString() ?: return null
    val timestamp = parts[2].substringAfter('=').toULongOrNull() ?: return null
    val trace = parts[3].substringAfter('=').toULongOrNull() ?: return null
    val codes = LongArray(parts.size - 4)
    val values = LongArray(parts.size - 4)
    var size = 0
    var wallClockIndex = -1
    for (i in 4 until parts.size) {
        val code = parts[i].substringBefore('=').toLongOrNull() ?: return null
        val value = parts[i].substringAfter('=').toLongOrNull() ?: return null
        var index = 0
        while (index < size && codes[index] != code) index++
        if (index == size) {
            codes[size++] = code
            if (code == 74L) wallClockIndex = index
        }
        values[index] = value
    }
    return OtlpRecord(event, session, timestamp, trace, codes.copyOf(size), values.copyOf(size),
        wallClockIndex >= 0, if (wallClockIndex >= 0) values[wallClockIndex] else 0L)
}

internal const val MAX_REPORT_BODY_BYTES = 4 * 1024 * 1024
internal data class BoundedOtlpPayload(val gzipBytes: ByteArray, val emittedEvents: Int, val consumedLines: Int)

private object CapExceededException : RuntimeException(null, null, false, false)

private class CappedCountingOutputStream(private val capBytes: Int = MAX_REPORT_BODY_BYTES) : OutputStream() {
    private var count = 0
    override fun write(b: Int) {
        if (++count >= capBytes) throw CapExceededException
    }
    override fun write(b: ByteArray, off: Int, len: Int) {
        if (len >= capBytes - count) throw CapExceededException
        count += len
    }
}

private class OtlpJsonWriter(private val output: OutputStream) {
    private val buffer = ByteArray(8192)
    private var size = 0

    private fun byte(value: Int) {
        if (size == buffer.size) flush()
        buffer[size++] = value.toByte()
    }

    fun flush() {
        if (size > 0) output.write(buffer, 0, size)
        size = 0
    }

    fun raw(value: String) {
        for (char in value) byte(char.code)
    }

    fun string(value: String) {
        byte('"'.code)
        var i = 0
        while (i < value.length) {
            val c = value[i++]
            when {
                c == '"' || c == '\\' || c == '/' -> { byte('\\'.code); byte(c.code) }
                c.code < 0x20 -> {
                    raw("\\u00")
                    val hex = "0123456789abcdef"
                    byte(hex[c.code shr 4].code)
                    byte(hex[c.code and 15].code)
                }
                c.code < 0x80 -> byte(c.code)
                c.code < 0x800 -> {
                    byte(0xc0 or (c.code shr 6))
                    byte(0x80 or (c.code and 0x3f))
                }
                c.isHighSurrogate() && i < value.length && value[i].isLowSurrogate() -> {
                    val cp = Character.toCodePoint(c, value[i++])
                    byte(0xf0 or (cp shr 18))
                    byte(0x80 or ((cp shr 12) and 0x3f))
                    byte(0x80 or ((cp shr 6) and 0x3f))
                    byte(0x80 or (cp and 0x3f))
                }
                c.isSurrogate() -> byte('?'.code)
                else -> {
                    byte(0xe0 or (c.code shr 12))
                    byte(0x80 or ((c.code shr 6) and 0x3f))
                    byte(0x80 or (c.code and 0x3f))
                }
            }
        }
        byte('"'.code)
    }

    fun attribute(key: String, value: String, integer: Boolean = false) {
        raw("{\"key\":")
        string(key)
        raw(if (integer) ",\"value\":{\"intValue\":" else ",\"value\":{\"stringValue\":")
        string(value)
        raw("}}")
    }
}

/** Maps build metadata such as `+` onto OTLP attribute characters and bounds the length to 64. */
private fun sanitizeOtlpValue(value: String): String = value.replace(OTLP_UNSAFE_CHARACTERS, "-").take(64)

internal fun serializeBoundedGzipped(
    records: List<String>,
    appVersion: String,
    sourceCommit: String?,
    nativeProfile: String?,
    environment: String,
    kind: DiagnosticsOtlpKind,
    nowEpochNanos: Long,
): BoundedOtlpPayload {
    val wireAppVersion = sanitizeOtlpValue(appVersion).ifEmpty { "unknown" }
    val wireSourceCommit = sourceCommit?.takeIf(String::isNotBlank)?.let(::sanitizeOtlpValue)
    val wireNativeProfile = nativeProfile?.takeIf(String::isNotBlank)?.let(::sanitizeOtlpValue)
    require(environment == "production" || environment == "development")
    require(nowEpochNanos >= 0)
    when (kind) {
        is DiagnosticsOtlpKind.Report -> require(kind.reportId.matches(OTLP_ATTRIBUTE_VALUE))
        is DiagnosticsOtlpKind.Continuous -> require(kind.streamId.matches(OTLP_ATTRIBUTE_VALUE))
    }
    val parsed = Array(records.size) { parseRecord(records[it]) }
    val excluded = BooleanArray(records.size)

    fun write(output: OutputStream, end: Int): Int {
        val anchors = HashMap<String, OtlpRecord>()
        for (i in 0 until end) {
            val record = parsed[i] ?: continue
            if (!excluded[i] && record.event == 31L && record.hasWallClockField) anchors[record.session] = record
        }
        val writer = OtlpJsonWriter(output)
        writer.raw("{\"resourceLogs\":[{\"resource\":{\"attributes\":[")
        writer.attribute("service.namespace", "peppy")
        writer.raw(","); writer.attribute("service.name", "peppy-client-diagnostics")
        writer.raw(","); writer.attribute("deployment.environment", environment)
        writer.raw(","); writer.attribute("client.platform", "android")
        writer.raw(","); writer.attribute("diagnostics.ingest_kind",
            if (kind is DiagnosticsOtlpKind.Report) "report" else "continuous")
        writer.raw("]},\"scopeLogs\":[{\"scope\":{\"name\":\"peppy.diagnostics\",\"version\":\"3\"},\"logRecords\":[")
        var emitted = 0
        for (i in 0 until end) {
            val record = parsed[i] ?: continue
            if (excluded[i]) continue
            if (emitted++ > 0) writer.raw(",")
            writer.raw("{\"timeUnixNano\":")
            writer.string(nowEpochNanos.toString())
            writer.raw(",\"body\":{\"stringValue\":\"\"},\"attributes\":[")
            var first = true
            fun add(key: String, value: String, integer: Boolean = false) {
                if (!first) writer.raw(",")
                first = false
                writer.attribute(key, value, integer)
            }
            when (kind) {
                is DiagnosticsOtlpKind.Report -> {
                    add("peppy.report_id", kind.reportId)
                    add("peppy.category", kind.category.wireName)
                }
                is DiagnosticsOtlpKind.Continuous -> add("peppy.stream_id", kind.streamId)
            }
            add("peppy.app_version", wireAppVersion)
            wireSourceCommit?.let { add("peppy.source_commit", it) }
            wireNativeProfile?.let { add("peppy.native_profile", it) }
            add("peppy.session_token", record.session)
            add("peppy.client_timestamp_ms", record.timestamp.toString(), record.timestamp <= Long.MAX_VALUE.toULong())
            anchors[record.session]?.let { anchor ->
                val estimate = BigInteger.valueOf(anchor.wallClockFieldValue)
                    .add(BigInteger(record.timestamp.toString())).subtract(BigInteger(anchor.timestamp.toString()))
                if (estimate.bitLength() < 64) add("peppy.estimated_wall_clock_ms", estimate.toString(), true)
            }
            add("peppy.event_code", record.event.toString(), true)
            add("peppy.event_name", EVENT_NAMES[record.event] ?: "unknown")
            add("peppy.trace_seq", record.trace.toString(), record.trace <= Long.MAX_VALUE.toULong())
            for (field in record.fieldCodes.indices) {
                FIELD_NAMES[record.fieldCodes[field]]?.let { add(it, record.fieldValues[field].toString(), true) }
            }
            writer.raw("]}")
        }
        writer.raw("]}]}]}")
        writer.flush()
        return emitted
    }

    fun fitsUnderCap(end: Int): Boolean = try {
        write(CappedCountingOutputStream(), end)
        true
    } catch (_: CapExceededException) {
        false
    }

    fun payload(end: Int, consumed: Int): BoundedOtlpPayload {
        val output = ByteArrayOutputStream()
        val emitted = GZIPOutputStream(output).use { write(it, end) }
        return BoundedOtlpPayload(output.toByteArray(), emitted, consumed)
    }

    if (fitsUnderCap(records.size)) return payload(records.size, records.size)
    when (kind) {
        is DiagnosticsOtlpKind.Continuous -> {
            var low = 0
            var high = records.size
            while (low < high) {
                val middle = (low + high + 1) / 2
                if (fitsUnderCap(middle)) low = middle else high = middle - 1
            }
            if (low == 0 && records.isNotEmpty()) return BoundedOtlpPayload(ByteArray(0), 0, 1)
            return payload(low, low)
        }
        is DiagnosticsOtlpKind.Report -> {
            val dropOrder = IntArray(records.size)
            var next = 0
            for (i in parsed.indices) if (parsed[i]?.event != 31L) dropOrder[next++] = i
            for (i in parsed.indices) if (parsed[i]?.event == 31L) dropOrder[next++] = i
            var excludedCount = 0
            fun exclude(count: Int) {
                while (excludedCount < count) excluded[dropOrder[excludedCount++]] = true
                while (excludedCount > count) excluded[dropOrder[--excludedCount]] = false
            }
            var low = 0
            var high = records.size
            while (low < high) {
                val middle = (low + high) / 2
                exclude(middle)
                if (fitsUnderCap(records.size)) high = middle else low = middle + 1
            }
            exclude(low)
            return payload(records.size, records.size)
        }
    }
}
