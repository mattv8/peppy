package dev.peppy.mobile.mms

import android.content.ContentResolver
import android.content.Context
import android.database.Cursor
import android.database.sqlite.SQLiteException
import android.net.Uri
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.charset.Charset
import java.nio.charset.CodingErrorAction

data class MmsProviderPart(val providerPartId: Long, val sequence: Int?, val mediaType: String?, val name: String?, val charset: Int?, val text: String?, val contentUri: Uri)
data class MmsProviderRecord(val id: Long, val threadId: Long?, val subscriptionId: Int?, val messageBox: Int?, val dateMs: Long?, val transactionId: String?, val subject: String?, val sender: List<String>, val toRecipients: List<String>, val ccRecipients: List<String>, val bccRecipients: List<String>, val messageType: Int?, val expiry: Long?, val parts: List<MmsProviderPart>, val ready: Boolean, val error: String?, val restricted: Boolean = false, val textOnly: Boolean = false, val read: Boolean? = null)
data class MmsProviderPage(val records: List<MmsProviderRecord>, val scannedThroughId: Long)
class MmsProviderException(message: String) : IllegalStateException(message)

/**
 * Process-wide discovery of the optional `restricted` and `text_only` message columns, which some
 * providers (Android 14 AOSP) lack. Probed at most once; an inconclusive probe is not cached.
 */
class MmsOptionalColumns {
    private val lock = Any()
    @Volatile private var flagsSupported: Boolean? = null
    @Volatile private var readSupported: Boolean? = null

    fun messageProjection(resolver: ContentResolver): Array<String> =
        MmsProviderReader.MESSAGE_BASE +
            (if (supportsFlags(resolver)) MmsProviderReader.OPTIONAL_MESSAGE else emptyArray()) +
            (if (supportsRead(resolver)) MmsProviderReader.READ_COLUMN else emptyArray())

    private fun supportsFlags(resolver: ContentResolver): Boolean {
        flagsSupported?.let { return it }
        synchronized(lock) {
            flagsSupported?.let { return it }
            val result = probe(resolver, MmsProviderReader.OPTIONAL_MESSAGE) ?: return false
            flagsSupported = result
            return result
        }
    }
    private fun supportsRead(resolver: ContentResolver): Boolean {
        readSupported?.let { return it }
        synchronized(lock) {
            readSupported?.let { return it }
            val result = probe(resolver, MmsProviderReader.READ_COLUMN) ?: return false
            readSupported = result
            return result
        }
    }

    /** Null when the provider returned no cursor, which says nothing about column support. */
    private fun probe(resolver: ContentResolver, columns: Array<String>): Boolean? = try {
        resolver.query(MmsProviderReader.MMS, arrayOf("_id") + columns, "1=0", null, null)?.use { true }
    } catch (e: IllegalArgumentException) {
        false
    } catch (e: SQLiteException) {
        false
    }
}

/** Bounded public-provider reader. A caller checkpoints only [scannedThroughId]. */
class MmsProviderReader(context: Context, private val optionalColumns: MmsOptionalColumns = processColumns) {
    private val resolver: ContentResolver = context.contentResolver
    fun page(afterId: Long, limit: Int): MmsProviderPage {
        require(afterId >= 0); val capped = limit.coerceIn(1, MAX_PAGE); val records = mutableListOf<MmsProviderRecord>(); var through = afterId
        val cursor = resolver.query(MMS, optionalColumns.messageProjection(resolver), "_id > ?", arrayOf(afterId.toString()), "_id ASC LIMIT $capped")
            ?: throw MmsProviderException("MMS provider returned no cursor")
        cursor.use { c ->
            val cols = MessageColumns(c)
            while (c.moveToNext() && records.size < capped) { val id = c.getLong(cols.id); through = id; records += readRow(id, c, cols) }
        }
        return MmsProviderPage(records, through)
    }
    fun descendingPage(cursor: Long?, upperBound: Long, floor: Long?, limit: Int): MmsProviderPage {
        require(upperBound >= 0); require(floor == null || floor >= 0)
        val capped = limit.coerceIn(1, MAX_PAGE); val records = mutableListOf<MmsProviderRecord>()
        val ceiling = cursor ?: upperBound; val minimum = floor ?: 0L
        val selection = if (cursor == null) "_id <= ? AND _id > ?" else "_id < ? AND _id > ?"
        val cursorResult = resolver.query(MMS, optionalColumns.messageProjection(resolver), selection, arrayOf(ceiling.toString(), minimum.toString()), "_id DESC LIMIT $capped")
            ?: throw MmsProviderException("MMS provider returned no cursor")
        cursorResult.use { c ->
            val cols = MessageColumns(c)
            while (c.moveToNext() && records.size < capped) { val id = c.getLong(cols.id); if (id > minimum && id <= ceiling) records += readRow(id, c, cols) }
        }
        return MmsProviderPage(records, records.lastOrNull()?.id ?: ceiling)
    }
    fun read(id: Long): MmsProviderRecord? {
        valid(id)
        (resolver.query(Uri.withAppendedPath(MMS, "$id"), optionalColumns.messageProjection(resolver), null, null, null)
            ?: throw MmsProviderException("MMS provider returned no message cursor")).use { c ->
            if (!c.moveToFirst()) return null
            return readRow(id, c, MessageColumns(c))
        }
    }
    /** Column indices of one message cursor, resolved once rather than per row. */
    private class MessageColumns(cursor: Cursor) {
        val id = cursor.getColumnIndexOrThrow("_id")
        val threadId = cursor.getColumnIndex("thread_id")
        val subId = cursor.getColumnIndex("sub_id")
        val msgBox = cursor.getColumnIndex("msg_box")
        val date = cursor.getColumnIndex("date")
        val trId = cursor.getColumnIndex("tr_id")
        val sub = cursor.getColumnIndex("sub")
        val type = cursor.getColumnIndex("m_type")
        val exp = cursor.getColumnIndex("exp")
        val restricted = cursor.getColumnIndex("restricted")
        val textOnly = cursor.getColumnIndex("text_only")
        val read = cursor.getColumnIndex("read")
    }
    private fun readRow(id: Long, c: Cursor, cols: MessageColumns): MmsProviderRecord {
        val type = c.longAt(cols.type)?.toInt(); val addresses = addresses(id)
        val expiryMs = expiryMs(c.longAt(cols.exp))
        var error: String? = when {
            type == 130 && expiryMs?.let { it <= System.currentTimeMillis() } == true -> "notification_expired"
            type == 130 -> "provider_content_pending"
            type !in setOf(128, 132) -> "unsupported_type"
            else -> null
        }
        val trId = c.stringAt(cols.trId); val subject = c.stringAt(cols.sub)
        val metadata = listOf(trId, subject); if (metadata.any { it != null && exceedsUtf8Limit(it, MAX_STRING) }) error = "metadata_overflow"
        if (addresses.error != null) error = addresses.error
        val parts = if (error == null) parts(id) else PartResult(emptyList(), null)
        if (parts.error != null) error = parts.error
        if (error == null && parts.value.isEmpty()) error = "provider_content_pending"
        val sub = c.longAt(cols.subId)?.toInt()?.takeIf { it >= 0 }
        return MmsProviderRecord(id, c.longAt(cols.threadId), sub, c.longAt(cols.msgBox)?.toInt(), c.longAt(cols.date)?.times(SECONDS_TO_MILLIS), bounded(trId), bounded(subject), addresses.from, addresses.to, addresses.cc, addresses.bcc, type, expiryMs, parts.value, error == null, error, c.longAt(cols.restricted) == 1L, c.longAt(cols.textOnly) == 1L, c.longAt(cols.read)?.let { it != 0L })
    }
    fun readPartText(part: MmsProviderPart, byteLimit: Int = MAX_TEXT): String? {
        require(byteLimit in 1..MAX_TEXT); valid(part.providerPartId); val charset = charset(part.charset)
        val bytes = part.text?.toByteArray(charset) ?: resolver.openInputStream(partUri(part.providerPartId))?.use { input -> boundedBytes(input, byteLimit) } ?: return null
        if (bytes.size > byteLimit) throw MmsProviderException("part text exceeds budget")
        return charset.newDecoder().onMalformedInput(CodingErrorAction.REPORT).onUnmappableCharacter(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(bytes)).toString()
    }
    fun copyPart(part: MmsProviderPart, destination: File, byteLimit: Long): Long {
        require(byteLimit in 1..MAX_PART); valid(part.providerPartId); var total = 0L; val temporary = File(destination.parentFile, ".${destination.name}.part")
        try { resolver.openInputStream(partUri(part.providerPartId))?.use { input -> FileOutputStream(temporary).use { output ->
            val buffer = ByteArray(16384); while (true) { val n = input.read(buffer); if (n < 0) break; total += n; if (total > byteLimit) throw MmsProviderException("part exceeds budget"); output.write(buffer, 0, n) }; output.fd.sync()
        } } ?: throw MmsProviderException("part unavailable")
            if (!temporary.renameTo(destination)) throw MmsProviderException("part copy failed"); return total
        } catch (e: Exception) { temporary.delete(); destination.delete(); throw e }
    }
    private fun parts(message: Long): PartResult {
        val values = mutableListOf<MmsProviderPart>(); var error: String? = null
        (resolver.query(PART, PART_COLUMNS, "mid=?", arrayOf("$message"), "seq ASC, _id ASC")
            ?: throw MmsProviderException("MMS provider returned no parts cursor")).use { c ->
            val idIndex = c.getColumnIndex("_id"); val seqIndex = c.getColumnIndex("seq"); val ctIndex = c.getColumnIndex("ct")
            val nameIndex = c.getColumnIndex("name"); val fnIndex = c.getColumnIndex("fn"); val chsetIndex = c.getColumnIndex("chset")
            val textIndex = c.getColumnIndex("text")
            while (c.moveToNext()) {
                if (values.size >= MAX_PARTS) { error = "too_many_parts"; break }; val id = c.longAt(idIndex) ?: continue; valid(id)
                val name = c.stringAt(nameIndex) ?: c.stringAt(fnIndex); if (name != null && exceedsUtf8Limit(name, MAX_STRING)) { error = "metadata_overflow"; continue }
                val text = c.stringAt(textIndex)
                if (text != null && exceedsUtf8Limit(text, MAX_TEXT)) {
                    error = "part_text_overflow"
                    continue
                }
                values += MmsProviderPart(id, c.longAt(seqIndex)?.toInt(), bounded(c.stringAt(ctIndex)), name, c.longAt(chsetIndex)?.toInt(), text, partUri(id))
            }
        }; return PartResult(values, error)
    }
    private fun addresses(message: Long): AddressResult {
        val from = mutableListOf<String>(); val to = mutableListOf<String>(); val cc = mutableListOf<String>(); val bcc = mutableListOf<String>(); var error: String? = null; var scanned = 0
        (resolver.query(Uri.withAppendedPath(Uri.withAppendedPath(MMS, "$message"), "addr"), arrayOf("address", "type"), "type IN (137,151,130,129)", null, null)
            ?: throw MmsProviderException("MMS provider returned no address cursor")).use { c -> val a = c.getColumnIndexOrThrow("address"); val t = c.getColumnIndexOrThrow("type"); while (c.moveToNext()) {
            if (++scanned > MAX_ADDRESS_ROWS) { error = "address_overflow"; break }; val value = c.getString(a) ?: continue; if (exceedsUtf8Limit(value, MAX_STRING)) { error = "address_overflow"; continue }; if (from.size + to.size + cc.size + bcc.size >= MAX_ADDRESSES) { error = "address_overflow"; break }; when (c.getInt(t)) { 137 -> from += value; 151 -> to += value; 130 -> cc += value; 129 -> bcc += value }
        } }; return AddressResult(from, to, cc, bcc, error)
    }
    private fun bounded(value: String?) = value?.takeIf { !exceedsUtf8Limit(it, MAX_STRING) }
    private fun expiryMs(seconds: Long?): Long? = seconds?.takeIf { it in 1..Long.MAX_VALUE / SECONDS_TO_MILLIS }?.times(SECONDS_TO_MILLIS)
    /** Avoids encoding only when three bytes per UTF-16 code unit still fit; the fallback retains encoder replacement semantics. */
    private fun exceedsUtf8Limit(value: String, limit: Int) =
        value.length > limit / 3 && value.toByteArray(Charsets.UTF_8).size > limit
    private fun boundedBytes(input: java.io.InputStream, limit: Int): ByteArray { val out = java.io.ByteArrayOutputStream(); val b = ByteArray(4096); while (true) { val n=input.read(b); if(n<0)break; if(out.size()+n>limit) throw MmsProviderException("part text exceeds budget"); out.write(b,0,n) }; return out.toByteArray() }
    private fun charset(mib: Int?): Charset = when (mib) { null, 106 -> Charsets.UTF_8; 3 -> Charsets.US_ASCII; 4 -> Charsets.ISO_8859_1; 17 -> Charset.forName("Shift_JIS"); 38 -> Charset.forName("EUC-KR"); 1013 -> Charset.forName("UTF-16BE"); 1014 -> Charset.forName("UTF-16LE"); 1015 -> Charsets.UTF_16; 2025 -> Charset.forName("GB2312"); 2026 -> Charset.forName("Big5"); else -> throw MmsProviderException("unsupported_charset") }
    private fun valid(id: Long) { require(id > 0) }; private fun partUri(id: Long)=Uri.withAppendedPath(PART,"$id")
    private fun Cursor.stringAt(idx:Int)=if (idx>=0) getString(idx) else null; private fun Cursor.longAt(idx:Int)=if (idx>=0&&!isNull(idx)) getLong(idx) else null
    private data class AddressResult(val from:List<String>,val to:List<String>,val cc:List<String>,val bcc:List<String>,val error:String?); private data class PartResult(val value:List<MmsProviderPart>,val error:String?)
    companion object { private const val SECONDS_TO_MILLIS = 1_000L; internal val MMS=Uri.parse("content://mms"); private val PART=Uri.parse("content://mms/part"); internal val MESSAGE_BASE=arrayOf("_id","thread_id","sub_id","msg_box","date","tr_id","sub","m_type","exp"); internal val OPTIONAL_MESSAGE=arrayOf("restricted","text_only"); internal val READ_COLUMN=arrayOf("read"); private val processColumns = MmsOptionalColumns(); private val PART_COLUMNS=arrayOf("_id","seq","ct","name","fn","chset","text"); const val MAX_PAGE=50; const val MAX_PARTS=10; const val MAX_TEXT=256*1024; const val MAX_PART=32L*1024*1024; const val MAX_STRING=4096; const val MAX_ADDRESSES=100; const val MAX_ADDRESS_ROWS=MAX_ADDRESSES * 2 }
}
