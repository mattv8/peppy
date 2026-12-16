package dev.peppy.mobile.sms

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.diagnostics.SyncTraceEvent
import dev.peppy.mobile.diagnostics.SyncTraceField

/** A provider row, kept local until the core durably records an acquisition. */
data class SmsProviderRecord(
    val id: Long,
    val threadId: Long?,
    val subscriptionId: Int?,
    val address: String?,
    val body: String?,
    val dateMs: Long?,
    val dateSentMs: Long?,
    val type: Int?,
    val read: Boolean?,
    val seen: Boolean?,
    val status: Int?,
    val creator: String?,
)

data class SmsProviderPage(val records: List<SmsProviderRecord>, val scannedThroughId: Long)

/** Provider failures, including a null cursor, are retryable failures rather than an empty scan. */
class SmsProviderException(message: String, cause: Throwable? = null) : IllegalStateException(message, cause)

/** Read-only, ascending, bounded access to Android's public SMS provider. */
class SmsProviderReader(context: Context) {
    private val resolver: ContentResolver = context.contentResolver
    private var diagnosticPass: ProviderDiagnosticPass? = null

    internal fun beginDiagnosticPass() {
        if (SyncDiagnostics.enabled) diagnosticPass = ProviderDiagnosticPass()
    }

    internal fun finishDiagnosticPass() {
        val pass = diagnosticPass ?: return
        diagnosticPass = null
        SyncDiagnostics.record(
            SyncTraceEvent.PROVIDER_QUERY,
            SyncTraceField.DURATION_MS to pass.durationMs,
            SyncTraceField.COUNT to pass.count,
            SyncTraceField.ROWS to pass.rows,
            SyncTraceField.PROVIDER_ERROR to pass.errors,
            SyncTraceField.SUCCESS to if (pass.errors == 0L) 1 else 0,
        )
    }

    fun highWater(): Long {
        var rows = 0L
        return diagnosedQuery(rows = { rows }) {
            query(SMS, arrayOf("_id"), null, null, "_id DESC LIMIT 1") { cursor ->
                if (cursor.moveToFirst()) {
                    rows = 1
                    cursor.longAt(cursor.getColumnIndex("_id")) ?: 0L
                } else 0L
            }
        }
    }

    fun page(afterId: Long, limit: Int): SmsProviderPage {
        require(afterId >= 0)
        val capped = limit.coerceIn(1, MAX_PAGE)
        val records = mutableListOf<SmsProviderRecord>()
        var through = afterId
        diagnosedQuery(rows = { records.size.toLong() }) {
            query(SMS, COLUMNS, "_id > ?", arrayOf(afterId.toString()), "_id ASC LIMIT $capped") { cursor ->
                val columns = SmsColumns(cursor)
                while (cursor.moveToNext() && records.size < capped) {
                    val id = cursor.longAt(columns.id) ?: throw SmsProviderException("provider row has no id")
                    if (id <= afterId) continue
                    through = id
                    records += record(cursor, columns, id)
                }
            }
        }
        records.sortBy { it.id }
        through = records.lastOrNull()?.id ?: afterId
        return SmsProviderPage(records, through)
    }

    /** Reads `(floor, upperBound]` newest-first; a cursor is the exclusive ceiling for the next page. */
    fun descendingPage(cursor: Long?, upperBound: Long, floor: Long?, limit: Int): SmsProviderPage {
        require(upperBound >= 0)
        require(floor == null || floor >= 0)
        val capped = limit.coerceIn(1, MAX_PAGE)
        val records = mutableListOf<SmsProviderRecord>()
        val ceiling = cursor ?: upperBound
        val selection = if (cursor == null) "_id <= ? AND _id > ?" else "_id < ? AND _id > ?"
        val minimum = floor ?: 0L
        diagnosedQuery(rows = { records.size.toLong() }) {
            query(SMS, COLUMNS, selection, arrayOf(ceiling.toString(), minimum.toString()), "_id DESC LIMIT $capped") { providerCursor ->
                val columns = SmsColumns(providerCursor)
                while (providerCursor.moveToNext() && records.size < capped) {
                    val id = providerCursor.longAt(columns.id) ?: throw SmsProviderException("provider row has no id")
                    if (id <= minimum || id > ceiling) continue
                    records += record(providerCursor, columns, id)
                }
            }
        }
        return SmsProviderPage(records, records.lastOrNull()?.id ?: ceiling)
    }

    fun read(id: Long): SmsProviderRecord? {
        require(id > 0)
        return diagnosedQuery(rows = { row: SmsProviderRecord? -> if (row == null) 0 else 1 }) {
            query(Uri.withAppendedPath(SMS, id.toString()), COLUMNS, null, null, null) { cursor ->
                if (cursor.moveToFirst()) record(cursor, SmsColumns(cursor), id) else null
            }
        }
    }

    private fun record(cursor: android.database.Cursor, columns: SmsColumns, id: Long) = SmsProviderRecord(
        id = id,
        threadId = cursor.longAt(columns.threadId),
        subscriptionId = cursor.longAt(columns.subId)?.toInt()?.takeIf { it >= 0 },
        address = cursor.stringAt(columns.address)?.bounded(),
        body = cursor.stringAt(columns.body)?.bounded(),
        // Android's SMS provider stores milliseconds, unlike the MMS provider's seconds field.
        // Zero (Android writes date_sent=0 for sends) or negative means unknown, never 1970.
        dateMs = cursor.longAt(columns.date)?.takeIf { it > 0 },
        dateSentMs = cursor.longAt(columns.dateSent)?.takeIf { it > 0 },
        type = cursor.longAt(columns.type)?.toInt(),
        read = cursor.longAt(columns.read)?.let { it != 0L },
        seen = cursor.longAt(columns.seen)?.let { it != 0L },
        status = cursor.longAt(columns.status)?.toInt(),
        creator = cursor.stringAt(columns.creator)?.bounded(),
    )

    /** UTF-16 code units encode to at most three UTF-8 bytes, so short values skip the encoder. */
    private fun String.bounded(): String? =
        takeIf { it.length <= MAX_STRING / 3 || it.toByteArray(Charsets.UTF_8).size <= MAX_STRING }

    private fun <T> query(
        uri: Uri,
        projection: Array<String>,
        selection: String?,
        selectionArgs: Array<String>?,
        order: String?,
        read: (android.database.Cursor) -> T,
    ): T = try {
        // Only a missing cursor is a provider failure; a null result (row absent) is a valid answer.
        val cursor = resolver.query(uri, projection, selection, selectionArgs, order)
            ?: throw SmsProviderException("SMS provider returned no cursor")
        cursor.use(read)
    } catch (error: SmsProviderException) {
        throw error
    } catch (error: SecurityException) {
        throw SmsProviderException("SMS provider permission denied", error)
    } catch (error: RuntimeException) {
        throw SmsProviderException("SMS provider query failed", error)
    }

    private fun <T> diagnosedQuery(rows: (T) -> Long, block: () -> T): T {
        if (!SyncDiagnostics.enabled) return block()
        diagnosticPass?.let { pass ->
            pass.count++
            if (pass.count > MAX_TIMED_PROVIDER_READS) {
                pass.durationMs = -1L
                return try {
                    block().also { pass.rows += rows(it) }
                } catch (error: Exception) {
                    pass.errors++
                    throw error
                }
            }
            val startedMs = SyncDiagnostics.nowMs()
            return try {
                block().also {
                    pass.rows += rows(it)
                    pass.durationMs += (SyncDiagnostics.nowMs() - startedMs).coerceAtLeast(0)
                }
            } catch (error: Exception) {
                pass.errors++
                pass.durationMs += (SyncDiagnostics.nowMs() - startedMs).coerceAtLeast(0)
                throw error
            }
        }
        return try {
            block().also { result ->
                SyncDiagnostics.record(
                    SyncTraceEvent.PROVIDER_QUERY,
                    SyncTraceField.DURATION_MS to -1L,
                    SyncTraceField.SUCCESS to 1,
                    SyncTraceField.ROWS to rows(result),
                )
            }
        } catch (error: Exception) {
            SyncDiagnostics.record(
                SyncTraceEvent.PROVIDER_QUERY,
                SyncTraceField.DURATION_MS to -1L,
                SyncTraceField.SUCCESS to 0,
                SyncTraceField.ROWS to 0,
            )
            throw error
        }
    }

    private fun android.database.Cursor.stringAt(index: Int): String? =
        index.takeIf { it >= 0 && !isNull(it) }?.let(::getString)

    private fun android.database.Cursor.longAt(index: Int): Long? =
        index.takeIf { it >= 0 && !isNull(it) }?.let(::getLong)

    /** Column indices resolved once per provider cursor; -1 when the provider omits a column. */
    private class SmsColumns(cursor: android.database.Cursor) {
        val id = cursor.getColumnIndex("_id")
        val threadId = cursor.getColumnIndex("thread_id")
        val subId = cursor.getColumnIndex("sub_id")
        val address = cursor.getColumnIndex("address")
        val body = cursor.getColumnIndex("body")
        val date = cursor.getColumnIndex("date")
        val dateSent = cursor.getColumnIndex("date_sent")
        val type = cursor.getColumnIndex("type")
        val read = cursor.getColumnIndex("read")
        val seen = cursor.getColumnIndex("seen")
        val status = cursor.getColumnIndex("status")
        val creator = cursor.getColumnIndex("creator")
    }

    companion object {
        private val SMS = Uri.parse("content://sms")
        private val COLUMNS = arrayOf("_id", "thread_id", "sub_id", "address", "body", "date", "date_sent", "type", "read", "seen", "status", "creator")
        const val MAX_PAGE = 50
        const val MAX_STRING = 32 * 1024
        private const val MAX_TIMED_PROVIDER_READS = 16
    }

    private class ProviderDiagnosticPass(
        var count: Long = 0,
        var rows: Long = 0,
        var errors: Long = 0,
        var durationMs: Long = 0,
    )
}
