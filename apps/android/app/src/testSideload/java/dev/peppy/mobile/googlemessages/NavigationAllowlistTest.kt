package dev.peppy.mobile.googlemessages

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NavigationAllowlistTest {
    @Test fun `permits only sign in and config routes`() {
        assertTrue(NavigationAllowlist.permits("https://accounts.google.nl/?value=|[]{}@\\ space"))
        assertTrue(NavigationAllowlist.permits("https://accounts.google.com/AccountChooser"))
        assertTrue(NavigationAllowlist.permits("https://accounts.youtube.com/SetSID"))
        assertTrue(NavigationAllowlist.permits("https://www.google.com/accounts/CheckCookie"))
        assertTrue(NavigationAllowlist.permits("https://messages.google.com/accounts/SetOSID?continue=x"))
        assertTrue(NavigationAllowlist.permits("https://messages.google.com/web/config?pli=1"))
        assertFalse(NavigationAllowlist.permits("https://messages.google.com/web/conversations"))
        assertFalse(NavigationAllowlist.permits("https://example.com/"))
    }

    @Test fun `recognizes config without retaining its query`() {
        assertTrue(NavigationAllowlist.isConfig("https://messages.google.com/web/config?pli=1"))
        assertFalse(NavigationAllowlist.isConfig("https://messages.google.com/accounts/SetOSID"))
        assertTrue(NavigationAllowlist.isConfig("https://messages.google.com/web/u/0/config"))
        assertFalse(NavigationAllowlist.isConfig("https://messages.google.com/web/u/x/config"))
        assertFalse(NavigationAllowlist.isConfig("https://messages.google.com./web/config"))
    }

    @Test fun `blocks only unpermitted Messages subresources`() {
        listOf(
            "https://www.gstatic.com/signin/v2/slid.css",
            "https://ssl.gstatic.com/accounts/v1.js",
            "https://fonts.gstatic.com/s/font.woff2",
            "https://apis.google.com/js/api.js",
            "https://play.google.com/log",
            "https://accounts.google.com/gsi/client",
            "https://messages.google.com/web/config?pli=1",
            "https://messages.google.com/accounts/SetOSID",
        ).forEach { assertFalse(NavigationAllowlist.blocksSubresource(it)) }

        listOf(
            "https://messages.google.com/web/conversations",
            "http://messages.google.com/web/config",
            "HTTPS://MESSAGES.GOOGLE.COM/web/conversations",
            "https://messages.google.com./web/conversations",
            "https://messages.google.com/invalid path",
        ).forEach { assertTrue(NavigationAllowlist.blocksSubresource(it)) }

        assertFalse(NavigationAllowlist.blocksSubresource("https://example.com/invalid path"))
    }

    @Test fun `permits supported Google sign in destinations`() {
        listOf(
            "HTTPS://ACCOUNTS.GOOGLE.COM:443/AccountChooser",
            "https://accounts.google.nl/", "https://accounts.google.de/", "https://accounts.google.co.uk/",
            "https://www.google.co.uk/accounts/CheckCookie", "https://gds.google.com/web/landing",
            "https://myaccount.google.com/accounts/SetOSID", "https://myaccount.google.com/interstitials/x",
            "https://consent.google.com/", "https://consent.google.nl/", "https://consent.youtube.com/",
            "https://messages.google.com/web/u/0/config",
        ).forEach { assertTrue(it, NavigationAllowlist.permits(it)) }
    }

    @Test fun `ignores unescaped query and fragment characters`() {
        val suffix = "?value=|[]{}@\\ space#fragment [ ] \\"
        listOf(
            "https://accounts.google.com/",
            "https://messages.google.com/accounts/SetOSID",
            "https://messages.google.com/web/config",
        ).forEach { assertTrue(it, NavigationAllowlist.permits(it + suffix)) }
        assertTrue(NavigationAllowlist.isConfig("https://messages.google.com/web/config$suffix"))
        assertFalse(NavigationAllowlist.blocksSubresource("https://messages.google.com/web/config$suffix"))
        assertTrue(NavigationAllowlist.blocksSubresource("https://messages.google.com/web/conversations$suffix"))
        assertEquals("accounts.google.com", NavigationAllowlist.displayHost("HTTPS://ACCOUNTS.GOOGLE.COM/$suffix"))
    }

    @Test fun `rejects unsafe or unrelated main frame destinations`() {
        listOf(
            "", "https://accounts.google.com.evil.com/", "https://accounts.google.com@evil.com/",
            "https://myaccount.google.com/security", "https://play.google.com/store/apps",
            "https://mail.google.com/mail/", "https://www.google.com/accounts/../search",
            "https://www.google.com/accounts/%2e%2e/search", "https://www.google.com/accounts/%2Fsearch",
            "https://www.google.com/accounts/%5csearch", "https://www.google.com/accounts/./x",
            "https://www.google.com/accounts/..", "https://www.google.com/accounts/.",
            "https://messages.google.com./web/config", "https://messages.google.com/web/conversations",
            "https://[::1]/", "https://accounts.google.com\\evil.com/", "http://accounts.google.com/",
            "https://accounts.google.com:8443/", "https://accounts.google.com:443:443/",
            "https://.accounts.google.com/", "https://accounts..google.com/", "https://accounts.google.com /",
            "https://accounts.google.com/\u007f", "intent://example", "javascript:alert(1)",
        ).forEach { assertFalse(it, NavigationAllowlist.permits(it)) }
    }

    @Test fun `subframes allow safe https and exact about documents`() {
        listOf(
            "about:blank", "ABOUT:SRCDOC", "https://www.gstatic.com/x.js",
            "https://content.googleapis.com/x", "https://messages.google.com/web/config",
        ).forEach { assertTrue(it, NavigationAllowlist.permitsSubframe(it)) }
        listOf(
            "about:blank#x", "https://messages.google.com/web/conversations",
            "https://messages.google.com./web/conversations", "http://www.gstatic.com/",
            "https://evil.example:8443/", "https://user@gstatic.com/", "intent://example",
            "javascript:alert(1)", "data:text/html,x", "file:///x",
        ).forEach { assertFalse(it, NavigationAllowlist.permitsSubframe(it)) }
    }

    @Test fun `display host rejects malformed and trailing dot urls`() {
        assertEquals("", NavigationAllowlist.displayHost("https://messages.google.com./web/config"))
        assertEquals("", NavigationAllowlist.displayHost("https://user@google.com/"))
        assertEquals("", NavigationAllowlist.displayHost("not a url"))
    }
}
