package dev.peppy.mobile.diagnostics

import okhttp3.Call
import okhttp3.CookieJar
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.ResponseBody
import org.json.JSONException
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.URI
import java.net.URISyntaxException
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction
import java.util.Locale
import java.util.concurrent.CancellationException
import java.util.concurrent.TimeUnit

internal data class ValidatedIngestEndpoint(val baseUrl: String, val hostDisplay: String)

/**
 * Accepts only `https://<DNS name or IPv4>[:port][/path]` without credentials, query, or fragment.
 * Returns null for anything else, including IPv6 literals and whitespace or control characters.
 */
internal fun parseDiagnosticsIngestUrl(raw: String?): ValidatedIngestEndpoint? {
    if (raw.isNullOrEmpty() || raw.any { it.isWhitespace() || it.isISOControl() }) return null
    var index = 0
    while (index < raw.length) {
        if (raw[index] != '%') {
            index++
            continue
        }
        val bytes = ByteArrayOutputStream()
        while (index < raw.length && raw[index] == '%') {
            if (index + 2 >= raw.length) return null
            val byte = raw.substring(index + 1, index + 3).toIntOrNull(16) ?: return null
            bytes.write(byte)
            index += 3
        }
        val decoded = try {
            Charsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(bytes.toByteArray()))
        } catch (_: java.nio.charset.CharacterCodingException) {
            return null
        }
        if (decoded.any { it.isISOControl() }) return null
    }
    val uri = try {
        URI(raw)
    } catch (_: URISyntaxException) {
        return null
    }
    val host = uri.host ?: return null
    val port = uri.port
    if (uri.scheme != "https" ||
        uri.rawUserInfo != null ||
        uri.rawQuery != null ||
        uri.rawFragment != null ||
        (port != -1 && port !in 1..65535) ||
        !isValidIngestHost(host)
    ) {
        return null
    }
    val normalizedHost = host.lowercase(Locale.ROOT)
    val hostDisplay = if (port == -1 || port == HTTPS_PORT) normalizedHost else "$normalizedHost:$port"
    val path = (uri.rawPath ?: "").trimEnd('/')
    return ValidatedIngestEndpoint(baseUrl = "https://$hostDisplay$path", hostDisplay = hostDisplay)
}

private const val HTTPS_PORT = 443
private const val MAX_RESPONSE_BYTES = 64 * 1024
private const val GRANT_ROUTE = "/hosted/v1/diagnostics/grant"
private const val REPORT_LOGS_PATH = "/report/v1/logs"
private const val AUTHENTICATED_LOGS_PATH = "/v1/logs"
private const val GRANT_PROJECT = "peppy"
private const val IPV4_OCTET = "(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])"
private const val DNS_LABEL = "[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?"
private val IPV4_HOST = Regex("$IPV4_OCTET(?:\\.$IPV4_OCTET){3}")
private val DNS_HOST = Regex("$DNS_LABEL(?:\\.$DNS_LABEL)*")
private val JSON_MEDIA_TYPE = "application/json".toMediaType()

private fun isValidIngestHost(host: String): Boolean =
    if (host.all { it.isDigit() || it == '.' }) {
        IPV4_HOST.matches(host)
    } else {
        host.length <= 253 && DNS_HOST.matches(host)
    }

/** Wire response from `POST /hosted/v1/diagnostics/grant`. Never print the token. */
internal class DiagnosticsGrantWireResponse(
    val grantToken: String,
    val expiresAtEpochSeconds: Long,
    val dailyBytes: Long,
    val ingestUrl: String,
) {
    override fun toString() = "DiagnosticsGrantWireResponse(redacted)"
}

internal interface DiagnosticsTransport {
    /** Anonymous report upload, guarded immediately before sending. */
    fun uploadReport(ingestBaseUrl: String, gzippedPayload: ByteArray, canProceed: () -> Boolean): Int

    /** Cancels in-flight report uploads. */
    fun cancelReportUploads() {}

    /** Mints a 7-day continuous-upload grant with the device bearer. Returns null unless HTTP 200 with a valid payload. */
    fun mintGrant(deviceBearer: String, hostedOrigin: String = "https://peppy.pro"): DiagnosticsGrantWireResponse?

    /**
     * Continuous auto-share upload authenticated by the grant token. [canProceed] is checked immediately before the
     * request is sent; a false result aborts the upload with a CancellationException. Returns the HTTP status code.
     */
    fun uploadContinuous(
        ingestBaseUrl: String,
        grantToken: String,
        gzippedPayload: ByteArray,
        canProceed: () -> Boolean,
    ): Int

    /** Cancels every continuous upload that is in flight. Transports without in-flight uploads do nothing. */
    fun cancelContinuousUploads() {}
}

/**
 * Dedicated diagnostics HTTP client. It deliberately bypasses the gateway HTTP stack and the sync
 * diagnostics, so uploads never produce `http_request` events about themselves.
 */
internal class OkHttpDiagnosticsTransport(private val client: OkHttpClient = defaultClient()) : DiagnosticsTransport {
    /** Guards its own contents: calls are added after the caller's check and removed when they finish. */
    private val activeContinuousCalls = HashSet<Call>()
    private val activeReportCalls = HashSet<Call>()

    override fun uploadReport(ingestBaseUrl: String, gzippedPayload: ByteArray, canProceed: () -> Boolean): Int {
        val call = client.newCall(logsRequest(ingestBaseUrl, REPORT_LOGS_PATH, gzippedPayload, authorization = null))
        synchronized(activeReportCalls) { activeReportCalls += call }
        try {
            if (!canProceed()) throw CancellationException("diagnostics report aborted before send")
            return call.execute().use { response -> response.code }
        } finally {
            synchronized(activeReportCalls) { activeReportCalls -= call }
        }
    }

    override fun cancelReportUploads() {
        val calls = synchronized(activeReportCalls) { activeReportCalls.toList() }
        calls.forEach(Call::cancel)
    }

    override fun mintGrant(deviceBearer: String, hostedOrigin: String): DiagnosticsGrantWireResponse? {
        val body = JSONObject().put("project", GRANT_PROJECT).toString().toRequestBody(JSON_MEDIA_TYPE)
        val request = Request.Builder()
            .url("$hostedOrigin$GRANT_ROUTE")
            .header("Authorization", "Bearer $deviceBearer")
            .header("Accept", "application/json")
            .post(body)
            .build()
        val (code, responseBody) = send(request)
        return if (code == 200) parseGrantResponse(responseBody) else null
    }

    override fun uploadContinuous(
        ingestBaseUrl: String,
        grantToken: String,
        gzippedPayload: ByteArray,
        canProceed: () -> Boolean,
    ): Int {
        val call = client.newCall(logsRequest(ingestBaseUrl, AUTHENTICATED_LOGS_PATH, gzippedPayload, "Bearer $grantToken"))
        // Registered before the check and outside the lock, so a cancel that arrives first cancels the call and the
        // check itself may call back into the controller without a lock-order cycle.
        synchronized(activeContinuousCalls) { activeContinuousCalls += call }
        try {
            if (!canProceed()) throw CancellationException("continuous diagnostics upload aborted before send")
            return call.execute().use { response -> response.code }
        } finally {
            synchronized(activeContinuousCalls) { activeContinuousCalls -= call }
        }
    }

    override fun cancelContinuousUploads() {
        val calls = synchronized(activeContinuousCalls) { activeContinuousCalls.toList() }
        calls.forEach(Call::cancel)
    }

    private fun logsRequest(
        ingestBaseUrl: String,
        path: String,
        gzippedPayload: ByteArray,
        authorization: String?,
    ): Request {
        require(parseDiagnosticsIngestUrl(ingestBaseUrl) != null) { "invalid diagnostics ingest URL" }
        val builder = Request.Builder()
            .url("$ingestBaseUrl$path")
            .header("Content-Encoding", "gzip")
            .post(gzippedPayload.toRequestBody(JSON_MEDIA_TYPE))
        authorization?.let { builder.header("Authorization", it) }
        return builder.build()
    }

    /** Returns the status code and the response body, read at most [MAX_RESPONSE_BYTES] bytes. */
    private fun send(request: Request): Pair<Int, String> =
        client.newCall(request).execute().use { response ->
            response.code to readBounded(response.body)
        }

    private fun readBounded(body: ResponseBody): String {
        val output = ByteArrayOutputStream()
        body.byteStream().use { input ->
            val buffer = ByteArray(8 * 1024)
            while (output.size() < MAX_RESPONSE_BYTES) {
                val read = input.read(buffer, 0, minOf(buffer.size, MAX_RESPONSE_BYTES - output.size()))
                if (read < 0) break
                output.write(buffer, 0, read)
            }
        }
        return String(output.toByteArray(), Charsets.UTF_8)
    }

    private fun parseGrantResponse(body: String): DiagnosticsGrantWireResponse? = try {
        val json = JSONObject(body)
        val grantToken = json.getString("grant_token")
        val ingestUrl = json.getString("ingest_url")
        if (grantToken.isEmpty() || parseDiagnosticsIngestUrl(ingestUrl) == null) {
            null
        } else {
            DiagnosticsGrantWireResponse(
                grantToken = grantToken,
                expiresAtEpochSeconds = json.getLong("expires_at"),
                dailyBytes = json.getLong("daily_bytes"),
                ingestUrl = ingestUrl,
            )
        }
    } catch (_: JSONException) {
        null
    }

    private companion object {
        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .followRedirects(false)
            .followSslRedirects(false)
            .cache(null)
            .cookieJar(CookieJar.NO_COOKIES)
            .connectTimeout(20, TimeUnit.SECONDS)
            .readTimeout(20, TimeUnit.SECONDS)
            .writeTimeout(20, TimeUnit.SECONDS)
            .build()
    }
}
