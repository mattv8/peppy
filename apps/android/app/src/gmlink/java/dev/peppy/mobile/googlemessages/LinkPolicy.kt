package dev.peppy.mobile.googlemessages

import java.io.File
import java.util.Locale
import org.json.JSONObject

class RunBackoff {
    private var retry = 0

    fun nextDelayMillis(): Long = DELAYS_MS[retry.coerceAtMost(DELAYS_MS.lastIndex)].also { retry++ }

    fun reset() {
        retry = 0
    }

    private companion object {
        val DELAYS_MS = longArrayOf(30_000L, 60_000L, 120_000L, 300_000L, 600_000L)
    }
}

internal enum class ServiceAction { STOP, RUN, WAIT }

internal fun nextServiceAction(status: LinkStatus, pairingInProgress: Boolean, running: Boolean): ServiceAction = when {
    pairingInProgress || status.state == "pairing" -> ServiceAction.WAIT
    status.state in TERMINAL_STATES -> ServiceAction.STOP
    status.state == "linked" && !running -> ServiceAction.RUN
    else -> ServiceAction.WAIT
}

private val TERMINAL_STATES = setOf("unlinked", "needs_relink", "signed_out")

data class FilteredCookies(val values: Map<String, String>) {
    override fun toString() = "FilteredCookies(names=${values.keys})"
}

object CookieFilter {
    val names = linkedSetOf("OSID", "SID", "HSID", "SSID", "APISID", "SAPISID", "__Secure-1PSIDTS")
    val requiredNames = names - "__Secure-1PSIDTS"

    fun required(header: String): FilteredCookies {
        val selected = header.split(';').mapNotNull { part ->
            val separator = part.indexOf('=')
            if (separator <= 0) null else part.substring(0, separator).trim() to part.substring(separator + 1)
        }.filter { (name, _) -> name in names }
        require(selected.groupBy { it.first }.values.none { it.size > 1 }) { "duplicate cookie name" }
        val cookies = selected.toMap()
        require(cookies.keys.containsAll(requiredNames) && cookies.values.none(String::isEmpty)) { "required cookies missing" }
        return FilteredCookies(cookies)
    }

    fun json(cookies: FilteredCookies): ByteArray = JSONObject(cookies.values).toString().toByteArray(Charsets.UTF_8)
}

object NavigationAllowlist {
    private const val MESSAGES_HOST = "messages.google.com"
    private const val CONFIG_PATH = "/web/config"
    private val GOOGLE_DOMAINS = setOf(
        "google.com", "google.nl", "google.de", "google.fr", "google.es", "google.it", "google.be",
        "google.at", "google.ch", "google.se", "google.no", "google.dk", "google.fi", "google.pl",
        "google.pt", "google.ie", "google.cz", "google.ro", "google.hu", "google.gr", "google.sk",
        "google.bg", "google.hr", "google.si", "google.lt", "google.lv", "google.ee", "google.lu",
        "google.ca", "google.co.uk", "google.com.au", "google.co.nz", "google.co.jp", "google.co.kr",
        "google.co.in", "google.com.br", "google.com.mx", "google.com.ar", "google.cl", "google.com.co",
        "google.com.pe", "google.co.za", "google.com.sg", "google.com.hk", "google.com.tw", "google.com.tr",
        "google.com.ua", "google.com.eg", "google.com.sa", "google.ae", "google.co.il", "google.com.ph",
        "google.co.id", "google.com.my", "google.co.th", "google.com.vn", "google.co.ke", "google.com.ng",
        "google.com.pk", "google.com.bd",
    )
    private val hostPattern = Regex("^[a-z0-9.-]+$")
    private val accountConfigPath = Regex("^/web/u/[0-9]+/config$")
    private val encodedPathCharacter = Regex("%(?:2f|5c|2e)", RegexOption.IGNORE_CASE)

    private data class ParsedUrl(val scheme: String, val host: String, val path: String)

    private fun parse(url: String): ParsedUrl? {
        val prefix = url.substringBefore('#').substringBefore('?')
        if (prefix.isEmpty() || prefix.any { it <= '\u001f' || it == '\u007f' || it.isWhitespace() || it == '\\' }) return null
        val separator = prefix.indexOf("://")
        if (separator <= 0) return null
        val scheme = prefix.substring(0, separator).lowercase(Locale.ROOT)
        val remainder = prefix.substring(separator + 3)
        val authority = remainder.substringBefore('/')
        val path = if ('/' in remainder) "/" + remainder.substringAfter('/') else "/"
        if (authority.isEmpty() || authority.any { it == '@' || it == '[' || it == ']' }) return null
        val colon = authority.indexOf(':')
        if (colon >= 0 && (authority.indexOf(':', colon + 1) >= 0 ||
                scheme == "https" && authority.substring(colon + 1) != "443")) return null
        val host = (if (colon >= 0) authority.substring(0, colon) else authority).lowercase(Locale.ROOT)
        if (!hostPattern.matches(host) || host.startsWith('.') || ".." in host || host.trimEnd('.').isEmpty()) return null
        if ("/./" in path || "/../" in path || path.endsWith("/.") || path.endsWith("/..") ||
            encodedPathCharacter.containsMatchIn(path)) return null
        return ParsedUrl(scheme, host, path)
    }

    private fun isGoogleSubdomain(host: String, prefix: String): Boolean =
        host.startsWith("$prefix.") && host.removePrefix("$prefix.") in GOOGLE_DOMAINS

    private fun isConfigPath(path: String): Boolean = path == CONFIG_PATH || accountConfigPath.matches(path)

    fun permits(url: String): Boolean = parse(url)?.let(::permitsParsed) ?: false

    private fun permitsParsed(parsed: ParsedUrl): Boolean {
        val (scheme, host, path) = parsed
        return scheme == "https" && !host.endsWith('.') && (
            isGoogleSubdomain(host, "accounts") ||
                host == "accounts.youtube.com" ||
                isGoogleSubdomain(host, "www") && path.startsWith("/accounts/") ||
                host == "gds.google.com" ||
                host == "myaccount.google.com" && (path == "/accounts/SetOSID" || path.startsWith("/interstitials/")) ||
                isGoogleSubdomain(host, "consent") || host == "consent.youtube.com" ||
                host == MESSAGES_HOST && (path == "/accounts/SetOSID" || isConfigPath(path)))
    }

    private fun blocksSubresourceParsed(parsed: ParsedUrl): Boolean =
        parsed.host.trimEnd('.') == MESSAGES_HOST && !permitsParsed(parsed)

    fun permitsSubframe(url: String): Boolean {
        if (url.equals("about:blank", ignoreCase = true) || url.equals("about:srcdoc", ignoreCase = true)) return true
        val parsed = parse(url) ?: return false
        return parsed.scheme == "https" && !parsed.host.endsWith('.') && !blocksSubresourceParsed(parsed)
    }

    fun blocksSubresource(url: String): Boolean {
        val parsed = parse(url)
        return if (parsed != null) {
            blocksSubresourceParsed(parsed)
        } else {
            url.startsWith("http://$MESSAGES_HOST", ignoreCase = true) ||
                url.startsWith("https://$MESSAGES_HOST", ignoreCase = true)
        }
    }

    fun isConfig(url: String): Boolean {
        val parsed = parse(url) ?: return false
        return parsed.scheme == "https" && parsed.host == MESSAGES_HOST && isConfigPath(parsed.path)
    }

    fun displayHost(url: String): String = parse(url)?.host?.takeIf { !it.endsWith('.') }.orEmpty()
}

object WebViewDataFiles {
    fun deleteStaleData(dataDir: File, cacheDir: File): Boolean {
        // This app has no other WebView; the default profile belongs exclusively to Google Messages link.
        val profileDeleted = File(dataDir, "app_webview").deleteRecursivelyOrMissing()
        val cacheDeleted = File(cacheDir, "WebView").deleteRecursivelyOrMissing()
        val chromiumCacheDeleted = File(cacheDir, "org.chromium.android_webview").deleteRecursivelyOrMissing()
        return profileDeleted && cacheDeleted && chromiumCacheDeleted
    }

    private fun File.deleteRecursivelyOrMissing(): Boolean = !exists() || deleteRecursively()
}
