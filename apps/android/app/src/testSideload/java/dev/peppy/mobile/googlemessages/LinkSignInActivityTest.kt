package dev.peppy.mobile.googlemessages

import android.app.Activity
import android.content.res.Configuration
import android.net.Uri
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.ValueCallback
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.ImageButton
import android.widget.ProgressBar
import android.widget.TextView
import dev.peppy.mobile.R
import dev.peppy.mobile.diagnostics.SyncDiagnostics
import dev.peppy.mobile.gateway.GatewayTestBase
import java.io.ByteArrayInputStream
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import uniffi.peppy_mobile_bindings.NativeRcsLinkState

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = LinkTestApplication::class)
class LinkSignInActivityTest : GatewayTestBase() {
    @After
    fun reset() {
        LinkSignInRuntime.resetForTest()
        LinkRuntime.resetForTest()
        LinkCoreBridge.resetForTest()
    }

    @Test
    fun `failed startup wipe finishes blocked and releases untouched lease without jar access`() {
        val startup = ControlledStartup()
        val cookieManagerRequests = AtomicInteger()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { false }
        LinkTestDeps.cookieManager = {
            cookieManagerRequests.incrementAndGet()
            CookieManager.getInstance()
        }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        val activity = controller.get()
        startup.run()
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "blocked")
        assertEquals(0, cookieManagerRequests.get())
        assertNextLeaseAvailable()
        controller.destroy()
    }

    @Test
    fun `non-pairable existing link finishes error and releases untouched lease without jar access`() {
        val startup = ControlledStartup()
        val cookieManagerRequests = AtomicInteger()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { true }
        LinkTestDeps.cookieManager = {
            cookieManagerRequests.incrementAndGet()
            CookieManager.getInstance()
        }
        LinkTestDeps.engine = availableEngine(LinkedHandle())
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        val activity = controller.get()
        startup.run()
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "error")
        assertEquals(0, cookieManagerRequests.get())
        assertNextLeaseAvailable()
        controller.destroy()
    }

    @Test
    fun `sign-in reads link status off the main thread`() {
        val startup = ControlledStartup()
        val statusReadOnMain = AtomicBoolean()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { true }
        LinkTestDeps.engine = availableEngine(object : LinkedHandle() {
            override fun status(): String {
                statusReadOnMain.set(Thread.currentThread() === Looper.getMainLooper().thread)
                return super.status()
            }
        })
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        startup.run()
        shadowOf(Looper.getMainLooper()).idle()

        assertFalse(statusReadOnMain.get())
        controller.destroy()
    }

    @Test
    fun `sign-in screen keeps Cancel without Google blocked sign-in`() {
        val startup = ControlledStartup()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { true }
        LinkTestDeps.engine = availableEngine(object : LinkedHandle() {
            override fun status() = "{\"state\":\"unlinked\"}"
        })
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        val activity = controller.get()
        startup.run()
        shadowOf(Looper.getMainLooper()).idle()

        val buttonTexts = descendantViews(activity.window.decorView)
            .filterIsInstance<Button>()
            .map { it.text.toString() }
        assertTrue(buttonTexts.contains("Cancel"))
        assertFalse(buttonTexts.contains("Google blocked sign-in"))
        controller.destroy()
    }

    @Test
    fun `finished config page with sign-in cookies starts pairing without a confirmation screen`() {
        val pairing = QueueExecutor()
        val pairCalls = AtomicInteger()
        val controller = startSignInWithPairableLink(pairing, onPair = { pairCalls.incrementAndGet() })
        val activity = controller.get()
        seedSignInCookies()

        finishConfigPage(activity)

        assertFinishedWith(activity, "pairing_started")
        assertEquals(activity.getString(R.string.peppy_google_messages_link_signin_finishing), loadingText(activity))
        assertEquals(1, pairing.size)
        assertEquals(0, pairCalls.get())
        pairing.runAll()
        assertEquals(1, pairCalls.get())
        assertNull(pendingCookiesOf(activity))
        assertNextLeaseAvailable()
        controller.destroy()
    }

    @Test
    fun `second config page finish does not queue a second pairing`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        seedSignInCookies()
        val webView = webViewOf(activity)

        firePageFinished(webView)
        firePageFinished(webView)

        assertEquals(1, pairing.size)
        controller.destroy()
    }

    @Test
    fun `back after cookie capture does not start a second pairing or change the outcome`() {
        val pairing = QueueExecutor()
        val pairCalls = AtomicInteger()
        val controller = startSignInWithPairableLink(pairing, onPair = { pairCalls.incrementAndGet() })
        val activity = controller.get()
        seedSignInCookies()
        finishConfigPage(activity)

        activity.onBackPressedDispatcher.onBackPressed()
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "pairing_started")
        assertEquals(1, pairing.size)
        pairing.runAll()
        assertEquals(1, pairCalls.get())
        controller.destroy()
    }

    @Test
    fun `back during a pending pairing handoff cancels without queueing pairing`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        seedSignInCookies()
        LinkSignInActivity::class.java.getDeclaredField("pendingCookies").apply {
            isAccessible = true
            set(activity, FilteredCookies(emptyMap()))
        }

        activity.onBackPressedDispatcher.onBackPressed()
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "cancelled")
        assertEquals(0, pairing.size)
        assertTrue(CookieManager.getInstance().getCookie(CONFIG_URL).isNullOrEmpty())
        assertNextLeaseAvailable()
        controller.destroy()
    }

    @Test
    fun `sign-in cookies are wiped before pairing is queued`() {
        var cookiesAtQueue: String? = null
        val pairing = QueueExecutor(onExecute = { cookiesAtQueue = CookieManager.getInstance().getCookie(CONFIG_URL) })
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        seedSignInCookies()

        finishConfigPage(activity)

        assertEquals(1, pairing.size)
        assertTrue(cookiesAtQueue.isNullOrEmpty())
        controller.destroy()
    }

    @Test
    fun `finished config page without sign-in cookies finishes cookies_missing without pairing`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()

        finishConfigPage(activity)

        assertFinishedWith(activity, "cookies_missing")
        assertEquals(0, pairing.size)
        controller.destroy()
    }

    @Test
    fun `cancel during sign-in wipes cookies and finishes cancelled without pairing`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        seedSignInCookies()

        descendantViews(activity.window.decorView)
            .filterIsInstance<Button>()
            .single { it.text.toString() == "Cancel" }
            .performClick()
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "cancelled")
        assertTrue(CookieManager.getInstance().getCookie(CONFIG_URL).isNullOrEmpty())
        assertEquals(0, pairing.size)
        controller.destroy()
    }

    @Test
    fun `queued retired pairing cannot publish prestart or open a replacement handle`() {
        enrollAndUnlock()
        val startup = ControlledStartup()
        val pairing = QueueExecutor()
        val diagnostics = mutableListOf<String>()
        val handle = PairCountingHandle()
        var opens = 0
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { false }
        LinkTestDeps.pairingExecutor = pairing
        LinkTestDeps.engine = object : LinkEngine {
            override val available = true
            override fun open(state: ByteArray, host: LinkHost): LinkHandle = handle.also { opens++ }
        }
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }
        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        val activity = controller.get()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, diagnostics::add, recordingThread = Thread.currentThread()) {
            queuePairing(activity)
            LinkRuntime.resetLocalState(activity)
            pairing.runAll()
        }

        // The reset's unlinked completion is durable; the retired pre-start never wrote unknown after it.
        assertEquals(NativeRcsLinkState.UNLINKED, persistedLinkState())
        assertEquals(0, opens)
        assertEquals(0, handle.pairCalls.get())
        assertEquals(listOf(17, 16).map { "event=27 session=1 timestamp_ms=10 trace=0 29=$it" }, diagnostics.filter { it.startsWith("event=27 ") })
        controller.destroy()
    }

    @Test
    fun `current queued pairing publishes prestart before native pair`() {
        enrollAndUnlock()
        val startup = ControlledStartup()
        val pairing = QueueExecutor()
        val stateAtNativePair = mutableListOf<NativeRcsLinkState?>()
        val handle = object : LinkedHandle() {
            // The pre-start lifecycle write must already be durable when native pairing starts.
            override fun pair(cookiesJson: ByteArray) { stateAtNativePair += persistedLinkState() }
        }
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { false }
        LinkTestDeps.pairingExecutor = pairing
        LinkTestDeps.engine = availableEngine(handle)
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        queuePairing(controller.get())
        pairing.runAll()

        assertEquals(listOf(NativeRcsLinkState.UNAVAILABLE), stateAtNativePair)
        controller.destroy()
    }

    @Test
    fun `failed lifecycle fence prevents native pair and records persistence failure`() {
        val startup = ControlledStartup()
        val handle = PairCountingHandle()
        val pairing = QueueExecutor()
        val diagnostics = mutableListOf<String>()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { false }
        // No enrolled gateway: the real lifecycle write returns false, so pairing never reaches native pair.
        LinkTestDeps.engine = availableEngine(handle)
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }
        LinkTestDeps.pairingExecutor = pairing

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        val activity = controller.get()
        startup.run()
        LinkSignInActivity::class.java.getDeclaredField("pendingCookies").apply {
            isAccessible = true
            set(activity, FilteredCookies(emptyMap()))
        }
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, diagnostics::add, recordingThread = Thread.currentThread()) {
            LinkSignInActivity::class.java.getDeclaredMethod("startPairing").apply {
                isAccessible = true
                invoke(activity)
            }
            pairing.runAll()
        }

        assertTrue(diagnostics.contains("event=27 session=1 timestamp_ms=10 trace=0 29=16"))
        awaitPairingCompletion()
        assertEquals(0, handle.pairCalls.get())
        controller.destroy()
    }

    @Test
    fun `sign-in WebView enables javascript and DOM storage and blocks file and content access`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val webView = webViewOf(controller.get())

        assertTrue(webView.settings.javaScriptEnabled)
        assertTrue(webView.settings.domStorageEnabled)
        assertFalse(webView.settings.allowFileAccess)
        assertFalse(webView.settings.allowContentAccess)
        controller.destroy()
    }

    @Test
    fun `intercept blocks disallowed main frame requests from a background thread and defers the notice to the looper`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        val notice = viewWithId(activity, R.id.google_messages_link_signin_notice)
        val diagnostics = CopyOnWriteArrayList<String>()

        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, diagnostics::add, recordingThread = null) {
            assertNull(client.shouldInterceptRequest(webView, request(ACCOUNT_URL, true)))

            val response = interceptOnBackgroundThread(client, webView, request(BLOCKED_URL, true, "POST"))
            assertNotNull(response)
            assertEquals(-1, response!!.data.read())
            assertEquals(View.GONE, notice.visibility)
            assertFalse(diagnostics.contains(diagnosticLine(NAVIGATION_BLOCKED)))

            shadowOf(Looper.getMainLooper()).idle()
            assertEquals(View.VISIBLE, notice.visibility)
            assertEquals(1, diagnostics.count { it == diagnosticLine(NAVIGATION_BLOCKED) })

            interceptOnBackgroundThread(client, webView, request(BLOCKED_URL, true, "POST"))
            shadowOf(Looper.getMainLooper()).idle()
            assertEquals(1, diagnostics.count { it == diagnosticLine(NAVIGATION_BLOCKED) })
        }
        controller.destroy()
    }

    @Test
    fun `background intercept queued before cancel records no diagnostic and does not crash`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        val notice = viewWithId(activity, R.id.google_messages_link_signin_notice)
        val diagnostics = CopyOnWriteArrayList<String>()

        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, diagnostics::add, recordingThread = null) {
            assertNotNull(interceptOnBackgroundThread(client, webView, request(BLOCKED_URL, true, "POST")))
            viewWithId(activity, R.id.google_messages_link_signin_cancel).performClick()
            shadowOf(Looper.getMainLooper()).idle()
        }

        assertFalse(diagnostics.contains(diagnosticLine(NAVIGATION_BLOCKED)))
        assertEquals(View.GONE, notice.visibility)
        assertFinishedWith(activity, "cancelled")
        controller.destroy()
    }

    @Test
    fun `start over clears history only after the chooser page finishes`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        client.onPageStarted(webView, ACCOUNT_URL, null)
        clickView(activity, R.id.google_messages_link_signin_start_over)

        client.onPageFinished(webView, ACCOUNT_URL)
        assertFalse(shadowOf(webView).wasClearHistoryCalled())

        client.onPageStarted(webView, ACCOUNT_CHOOSER, null)
        client.onPageFinished(webView, ACCOUNT_URL)
        assertFalse(shadowOf(webView).wasClearHistoryCalled())

        client.onPageFinished(webView, ACCOUNT_CHOOSER)
        assertTrue(shadowOf(webView).wasClearHistoryCalled())
        controller.destroy()
    }

    @Test
    fun `stale config finish after a newer page started does not capture cookies`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        seedSignInCookies()

        client.onPageStarted(webView, ACCOUNT_URL, null)
        client.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()
        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))

        client.onPageStarted(webView, CONFIG_URL, null)
        client.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()
        assertEquals(1, pairing.size)
        controller.destroy()
    }

    @Test
    fun `stale config finish while start over is pending does not capture cookies`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        seedSignInCookies()

        client.onPageStarted(webView, CONFIG_URL, null)
        clickView(activity, R.id.google_messages_link_signin_start_over)
        client.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()

        assertFalse(activity.isFinishing)
        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))
        controller.destroy()
    }

    @Test
    fun `stale config finish after reload or retry before new page starts does not capture cookies`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        seedSignInCookies()

        client.onPageStarted(webView, CONFIG_URL, null)
        clickView(activity, R.id.google_messages_link_signin_reload)
        client.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()

        assertFalse(activity.isFinishing)
        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))

        client.onPageStarted(webView, CONFIG_URL, null)
        client.onReceivedError(webView, request(CONFIG_URL, mainFrame = true), null)
        clickView(activity, R.id.google_messages_link_signin_error_retry)
        client.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()

        assertFalse(activity.isFinishing)
        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))
        controller.destroy()
    }

    @Test
    fun `intercept blocks disallowed main frame requests and shows notice`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        val diagnostics = withDiagnostics {
            assertNull(client.shouldInterceptRequest(webView, request(ACCOUNT_URL, true)))
            val response = client.shouldInterceptRequest(webView, request(BLOCKED_URL, true, "POST"))
            assertNotNull(response)
            assertEquals(-1, response!!.data.read())
            shadowOf(Looper.getMainLooper()).idle()
        }
        assertTrue(diagnostics.contains(diagnosticLine(NAVIGATION_BLOCKED)))
        assertEquals(View.VISIBLE, viewWithId(activity, R.id.google_messages_link_signin_notice).visibility)
        controller.destroy()
    }

    @Test
    fun `delayed cleanup destroys webview and fences back and late page finish until lease release`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        var destroyedBeforeRemove = false
        val cookies = DelayedCookieManager(CookieManager.getInstance()) {
            destroyedBeforeRemove = shadowOf(webView).wasDestroyCalled()
        }
        LinkTestDeps.cookieManager = { cookies }
        seedSignInCookies()

        clickView(activity, R.id.google_messages_link_signin_cancel)
        assertTrue(destroyedBeforeRemove)
        assertNotNull(cookies.callback)
        assertNull(webView.parent)
        assertNull(LinkSignInRuntime.acquireLease())
        activity.onBackPressedDispatcher.onBackPressed()
        client.onPageFinished(webView, CONFIG_URL)
        assertFalse(activity.isFinishing)
        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))
        assertNull(LinkSignInRuntime.acquireLease())

        cookies.complete()
        shadowOf(Looper.getMainLooper()).idle()
        assertFinishedWith(activity, "cancelled")
        assertNextLeaseAvailable()
        controller.destroy()
    }

    @Test
    fun `stale renderer loss leaves current sign in intact`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val current = webViewOf(activity)
        val stale = WebView(activity)
        val diagnostics = withDiagnostics {
            assertTrue(shadowOf(current).webViewClient.onRenderProcessGone(stale, null))
        }
        assertSame(current, webViewOf(activity))
        assertFalse(diagnostics.contains(diagnosticLine(RENDER_PROCESS_GONE)))
        assertNull(stale.parent)
        controller.destroy()
    }

    @Test
    fun `orientation change does not rebuild sign in hierarchy`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val parent = webView.parent
        val configuration = Configuration(activity.resources.configuration).apply {
            orientation = if (orientation == Configuration.ORIENTATION_PORTRAIT) Configuration.ORIENTATION_LANDSCAPE else Configuration.ORIENTATION_PORTRAIT
        }
        controller.configurationChange(configuration)
        assertSame(webView, webViewOf(activity))
        assertSame(parent, webView.parent)
        controller.destroy()
    }

    @Test
    fun `subframe navigation allows Google resources and blocks messages and intent targets`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val webView = webViewOf(controller.get())
        val client = shadowOf(webView).webViewClient

        val diagnostics = withDiagnostics {
            assertFalse(client.shouldOverrideUrlLoading(webView, request("about:blank", mainFrame = false)))
            assertFalse(client.shouldOverrideUrlLoading(webView, request("about:srcdoc", mainFrame = false)))
            assertFalse(client.shouldOverrideUrlLoading(webView, request("https://www.gstatic.com/x.js", mainFrame = false)))
            assertTrue(client.shouldOverrideUrlLoading(webView, request("https://messages.google.com/web/conversations", mainFrame = false)))
            assertTrue(client.shouldOverrideUrlLoading(webView, request("intent://foo", mainFrame = false)))
        }

        assertEquals(2, diagnostics.count { it == diagnosticLine(SUBFRAME_BLOCKED) })
        assertEquals(View.GONE, viewWithId(controller.get(), R.id.google_messages_link_signin_notice).visibility)
        controller.destroy()
    }

    @Test
    fun `blocked main-frame navigation shows an inline notice once and keeps the same WebView`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient

        val diagnostics = withDiagnostics {
            assertTrue(client.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true)))
            assertTrue(client.shouldOverrideUrlLoading(webView, request("$BLOCKED_URL/again", mainFrame = true)))
        }

        assertEquals(1, diagnostics.count { it == diagnosticLine(NAVIGATION_BLOCKED) })
        val notice = viewWithId(activity, R.id.google_messages_link_signin_notice)
        assertEquals(View.VISIBLE, notice.visibility)
        assertEquals(
            View.ACCESSIBILITY_LIVE_REGION_POLITE,
            (viewWithId(activity, R.id.google_messages_link_signin_notice_text) as TextView).accessibilityLiveRegion,
        )
        assertSame(webView, webViewOf(activity))
        controller.destroy()
    }

    @Test
    fun `dismiss hides the notice and the next page load re-arms the blocked diagnostic`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient
        val notice = viewWithId(activity, R.id.google_messages_link_signin_notice)

        val diagnostics = withDiagnostics {
            client.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true))
            clickView(activity, R.id.google_messages_link_signin_notice_dismiss)
            assertEquals(View.GONE, notice.visibility)

            client.onPageStarted(webView, ACCOUNT_URL, null)
            assertEquals(View.GONE, notice.visibility)
            client.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true))
        }

        assertEquals(2, diagnostics.count { it == diagnosticLine(NAVIGATION_BLOCKED) })
        assertEquals(View.VISIBLE, notice.visibility)
        controller.destroy()
    }

    @Test
    fun `start over from the blocked notice loads the account chooser and hides the notice`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        shadowOf(webView).webViewClient.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true))
        webView.loadUrl("https://accounts.google.com/other")

        clickView(activity, R.id.google_messages_link_signin_notice_start_over)

        assertEquals(ACCOUNT_CHOOSER, shadowOf(webView).lastLoadedUrl)
        assertEquals(View.GONE, viewWithId(activity, R.id.google_messages_link_signin_notice).visibility)
        assertSame(webView, webViewOf(activity))
        controller.destroy()
    }

    @Test
    fun `page start updates the host line and keeps the previous host for blank addresses`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val host = viewWithId(activity, R.id.google_messages_link_signin_host) as TextView

        shadowOf(webView).webViewClient.onPageStarted(webView, "https://accounts.youtube.com/signin", null)
        assertEquals("accounts.youtube.com", host.text.toString())
        assertTrue(host.contentDescription.toString().contains("accounts.youtube.com"))

        shadowOf(webView).webViewClient.onPageStarted(webView, "about:blank", null)
        assertEquals("accounts.youtube.com", host.text.toString())
        controller.destroy()
    }

    @Test
    fun `header controls have labels, 48dp targets and start over reloads the account chooser`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val reload = viewWithId(activity, R.id.google_messages_link_signin_reload) as ImageButton
        val startOver = viewWithId(activity, R.id.google_messages_link_signin_start_over) as ImageButton
        val minimumPx = 48 * activity.resources.displayMetrics.density

        assertTrue(reload.contentDescription.toString().isNotBlank())
        assertTrue(startOver.contentDescription.toString().isNotBlank())
        assertTrue(reload.layoutParams.width >= minimumPx && reload.layoutParams.height >= minimumPx)
        assertTrue(startOver.layoutParams.width >= minimumPx && startOver.layoutParams.height >= minimumPx)

        webView.loadUrl("https://accounts.google.com/other")
        startOver.performClick()
        assertEquals(ACCOUNT_CHOOSER, shadowOf(webView).lastLoadedUrl)
        assertSame(webView, webViewOf(activity))
        controller.destroy()
    }

    @Test
    fun `reload keeps the WebView and re-arms the blocked diagnostic`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val client = shadowOf(webView).webViewClient

        val diagnostics = withDiagnostics {
            client.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true))
            clickView(activity, R.id.google_messages_link_signin_reload)
            client.shouldOverrideUrlLoading(webView, request(BLOCKED_URL, mainFrame = true))
        }

        assertEquals(2, diagnostics.count { it == diagnosticLine(NAVIGATION_BLOCKED) })
        assertSame(webView, webViewOf(activity))
        controller.destroy()
    }

    @Test
    fun `page progress drives the native bar and hides it at completion`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val bar = viewWithId(activity, R.id.google_messages_link_signin_progress) as ProgressBar
        val chrome = shadowOf(webView).webChromeClient

        chrome.onProgressChanged(webView, 40)
        assertEquals(View.VISIBLE, bar.visibility)
        assertEquals(40, bar.progress)

        chrome.onProgressChanged(webView, 100)
        assertEquals(View.INVISIBLE, bar.visibility)
        controller.destroy()
    }

    @Test
    fun `main-frame load error on the config page suppresses cookie capture and shows the error screen`() {
        val pairing = QueueExecutor()
        val pairCalls = AtomicInteger()
        val controller = startSignInWithPairableLink(pairing, onPair = { pairCalls.incrementAndGet() })
        val activity = controller.get()
        val webView = webViewOf(activity)
        seedSignInCookies()
        val client = shadowOf(webView).webViewClient

        val diagnostics = withDiagnostics {
            client.onReceivedError(webView, request(CONFIG_URL, mainFrame = true), null)
            client.onPageFinished(webView, CONFIG_URL)
        }

        assertEquals(0, pairing.size)
        assertNull(pendingCookiesOf(activity))
        assertTrue(diagnostics.contains(diagnosticLine(LOAD_ERROR)))
        assertErrorMessage(activity, R.string.peppy_google_messages_link_signin_load_error)
        assertTrue(webViewsIn(activity).isEmpty())
        controller.destroy()
    }

    @Test
    fun `server error on the config page suppresses cookie capture and shows the server error copy`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        seedSignInCookies()
        val client = shadowOf(webView).webViewClient
        val response = WebResourceResponse("text/html", "utf-8", 500, "Server Error", emptyMap(), ByteArrayInputStream(ByteArray(0)))

        val diagnostics = withDiagnostics {
            client.onReceivedHttpError(webView, request(CONFIG_URL, mainFrame = true), response)
            client.onPageFinished(webView, CONFIG_URL)
        }

        assertEquals(0, pairing.size)
        assertTrue(diagnostics.contains(diagnosticLine(HTTP_ERROR)))
        assertErrorMessage(activity, R.string.peppy_google_messages_link_signin_server_error)
        controller.destroy()
    }

    @Test
    fun `renderer loss shows page-closed copy and try again rebuilds a fresh WebView`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val oldWebView = webViewOf(activity)

        val diagnostics = withDiagnostics {
            assertTrue(shadowOf(oldWebView).webViewClient.onRenderProcessGone(oldWebView, null))
        }

        assertTrue(diagnostics.contains(diagnosticLine(RENDER_PROCESS_GONE)))
        assertErrorMessage(activity, R.string.peppy_google_messages_link_signin_page_closed)
        assertTrue(webViewsIn(activity).isEmpty())

        clickView(activity, R.id.google_messages_link_signin_error_retry)

        val fresh = webViewOf(activity)
        assertNotSame(oldWebView, fresh)
        assertEquals(ACCOUNT_CHOOSER, shadowOf(fresh).lastLoadedUrl)
        controller.destroy()
    }

    @Test
    fun `error screen Cancel wipes sign-in cookies and finishes cancelled`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        seedSignInCookies()
        shadowOf(webView).webViewClient.onRenderProcessGone(webView, null)

        clickView(activity, R.id.google_messages_link_signin_error_cancel)
        shadowOf(Looper.getMainLooper()).idle()

        assertFinishedWith(activity, "cancelled")
        assertTrue(CookieManager.getInstance().getCookie(CONFIG_URL).isNullOrEmpty())
        controller.destroy()
    }

    @Test
    fun `renderer loss after cookie capture does not show error UI`() {
        val pairing = QueueExecutor()
        val controller = startSignInWithPairableLink(pairing)
        val activity = controller.get()
        val webView = webViewOf(activity)
        seedSignInCookies()
        finishConfigPage(activity)

        shadowOf(webView).webViewClient.onRenderProcessGone(webView, null)
        shadowOf(Looper.getMainLooper()).idle()

        assertEquals(1, pairing.size)
        assertEquals(activity.getString(R.string.peppy_google_messages_link_signin_finishing), loadingText(activity))
        assertTrue(descendantViews(activity.window.decorView).none { it.id == R.id.google_messages_link_signin_error })
        controller.destroy()
    }

    @Test
    fun `destroy after renderer loss still wipes sign-in cookies`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        seedSignInCookies()
        shadowOf(webView).webViewClient.onRenderProcessGone(webView, null)

        controller.destroy()
        shadowOf(Looper.getMainLooper()).idle()

        assertTrue(CookieManager.getInstance().getCookie(CONFIG_URL).isNullOrEmpty())
        assertNextLeaseAvailable()
    }

    @Test
    fun `config page without sign-in cookies records cookies_missing`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()

        val diagnostics = withDiagnostics { finishConfigPage(activity) }

        assertFinishedWith(activity, "cookies_missing")
        assertTrue(diagnostics.contains(diagnosticLine(COOKIES_MISSING)))
        controller.destroy()
    }

    @Test
    fun `dark and light switch keeps the live WebView and sign-in cookies`() {
        val controller = startSignInWithPairableLink(QueueExecutor())
        val activity = controller.get()
        val webView = webViewOf(activity)
        val reloadBeforeRebuild = viewWithId(activity, R.id.google_messages_link_signin_reload)
        reloadBeforeRebuild.requestFocus()
        assertTrue(reloadBeforeRebuild.hasFocus())
        seedSignInCookies()
        val dark = Configuration(activity.resources.configuration).apply {
            uiMode = (uiMode and Configuration.UI_MODE_NIGHT_MASK.inv()) or Configuration.UI_MODE_NIGHT_YES
        }

        controller.configurationChange(dark)
        shadowOf(Looper.getMainLooper()).idle()

        assertFalse(activity.isFinishing)
        assertSame(webView, webViewOf(activity))
        assertTrue(viewWithId(activity, R.id.google_messages_link_signin_reload).hasFocus())
        assertFalse(CookieManager.getInstance().getCookie(CONFIG_URL).isNullOrEmpty())
        controller.destroy()
    }

    private fun withDiagnostics(block: () -> Unit): List<String> {
        val diagnostics = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, diagnostics::add, recordingThread = Thread.currentThread()) {
            block()
        }
        return diagnostics
    }

    private fun diagnosticLine(code: Int) = "event=27 session=1 timestamp_ms=10 trace=0 29=$code"

    private fun request(url: String, mainFrame: Boolean, method: String = "GET"): WebResourceRequest = object : WebResourceRequest {
        override fun getUrl(): Uri = Uri.parse(url)
        override fun isForMainFrame(): Boolean = mainFrame
        override fun isRedirect(): Boolean = false
        override fun hasGesture(): Boolean = false
        override fun getMethod(): String = method
        override fun getRequestHeaders(): Map<String, String> = emptyMap()
    }

    // Runs the interception on a real background thread; the blocked-notice work is queued to the main looper.
    private fun interceptOnBackgroundThread(
        client: WebViewClient,
        webView: WebView,
        request: WebResourceRequest,
    ): WebResourceResponse? {
        val result = AtomicReference<WebResourceResponse?>()
        val worker = Thread { result.set(client.shouldInterceptRequest(webView, request)) }
        worker.start()
        worker.join(1_000)
        assertFalse("interception did not finish", worker.isAlive)
        return result.get()
    }

    private fun viewWithId(activity: Activity, id: Int): View =
        descendantViews(activity.window.decorView).single { it.id == id }

    private fun clickView(activity: Activity, id: Int) {
        viewWithId(activity, id).performClick()
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun webViewsIn(activity: Activity): List<WebView> =
        descendantViews(activity.window.decorView).filterIsInstance<WebView>().toList()

    private fun assertErrorMessage(activity: Activity, messageRes: Int) {
        val message = viewWithId(activity, R.id.google_messages_link_signin_error_message) as TextView
        assertEquals(activity.getString(messageRes), message.text.toString())
    }

    private fun startSignInWithPairableLink(
        pairing: QueueExecutor,
        onPair: () -> Unit = {},
    ): ActivityController<LinkSignInActivity> {
        enrollAndUnlock()
        val startup = ControlledStartup()
        LinkTestDeps.startupExecutor = startup::capture
        LinkTestDeps.awaitSignInReady = { true }
        LinkTestDeps.pairingExecutor = pairing
        LinkTestDeps.engine = availableEngine(object : LinkedHandle() {
            override fun status() = """{"state":"unlinked"}"""
            override fun pair(cookiesJson: ByteArray) = onPair()
        })
        LinkTestDeps.storeFactory = { EmptyLinkStateStorage }

        val controller = Robolectric.buildActivity(LinkSignInActivity::class.java).setup()
        startup.run()
        shadowOf(Looper.getMainLooper()).idle()
        return controller
    }

    // Robolectric's CookieManager keeps only the first "name=value" pair of each setCookie call.
    private fun seedSignInCookies() {
        CookieManager.getInstance().apply {
            SIGN_IN_COOKIES.forEach { setCookie(CONFIG_URL, "$it; Secure") }
        }
    }

    private fun finishConfigPage(activity: LinkSignInActivity) = firePageFinished(webViewOf(activity))

    private fun firePageFinished(webView: WebView) {
        shadowOf(webView).webViewClient.onPageFinished(webView, CONFIG_URL)
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun webViewOf(activity: LinkSignInActivity): WebView =
        descendantViews(activity.window.decorView).filterIsInstance<WebView>().single()

    private fun loadingText(activity: LinkSignInActivity): String =
        descendantViews(activity.window.decorView)
            .filterIsInstance<TextView>()
            .single { it.id == R.id.google_messages_link_signin_loading }
            .text.toString()

    private fun pendingCookiesOf(activity: LinkSignInActivity): Any? =
        LinkSignInActivity::class.java.getDeclaredField("pendingCookies").run {
            isAccessible = true
            get(activity)
        }

    private fun queuePairing(activity: LinkSignInActivity) {
        LinkSignInActivity::class.java.getDeclaredField("pendingCookies").apply {
            isAccessible = true
            set(activity, FilteredCookies(emptyMap()))
        }
        LinkSignInActivity::class.java.getDeclaredMethod("startPairing").apply {
            isAccessible = true
            invoke(activity)
        }
    }

    private fun awaitPairingCompletion() {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(1)
        while (LinkRuntime.pairingInProgress.get() && System.nanoTime() < deadline) Thread.yield()
        assertFalse(LinkRuntime.pairingInProgress.get())
    }

    private fun assertFinishedWith(activity: LinkSignInActivity, outcome: String) {
        val shadow = shadowOf(activity)
        assertTrue(activity.isFinishing)
        assertEquals(Activity.RESULT_OK, shadow.resultCode)
        assertEquals(outcome, shadow.resultIntent.getStringExtra("dev.peppy.mobile.googlemessages.outcome"))
    }

    private fun assertNextLeaseAvailable() {
        val next = LinkSignInRuntime.acquireLease()
        assertNotNull(next)
        LinkSignInRuntime.releaseLease(requireNotNull(next))
    }

    private fun descendantViews(view: View): Sequence<View> = sequence {
        yield(view)
        if (view is ViewGroup) {
            for (index in 0 until view.childCount) yieldAll(descendantViews(view.getChildAt(index)))
        }
    }

    private fun availableEngine(handle: LinkHandle) = object : LinkEngine {
        override val available = true
        override fun open(state: ByteArray, host: LinkHost): LinkHandle = handle
    }

    private class QueueExecutor(private val onExecute: () -> Unit = {}) : Executor {
        private val tasks = ArrayDeque<Runnable>()
        val size: Int get() = tasks.size
        override fun execute(command: Runnable) {
            onExecute()
            tasks.addLast(command)
        }
        fun runAll() { while (tasks.isNotEmpty()) tasks.removeFirst().run() }
    }

    private class DelayedCookieManager(
        private val delegate: CookieManager,
        private val onRemoveAll: () -> Unit = {},
    ) : CookieManager() {
        var callback: ValueCallback<Boolean>? = null
        override fun removeAllCookies(callback: ValueCallback<Boolean>?) {
            onRemoveAll()
            this.callback = callback
        }
        fun complete() {
            delegate.removeAllCookies(callback)
            callback = null
        }
        override fun setAcceptCookie(accept: Boolean) = delegate.setAcceptCookie(accept)
        override fun acceptCookie(): Boolean = delegate.acceptCookie()
        override fun setAcceptThirdPartyCookies(webView: WebView, accept: Boolean) = delegate.setAcceptThirdPartyCookies(webView, accept)
        override fun acceptThirdPartyCookies(webView: WebView): Boolean = delegate.acceptThirdPartyCookies(webView)
        override fun setCookie(url: String, value: String) = delegate.setCookie(url, value)
        override fun setCookie(url: String, value: String, callback: ValueCallback<Boolean>?) = delegate.setCookie(url, value, callback)
        override fun getCookie(url: String): String? = delegate.getCookie(url)
        override fun removeSessionCookie() = delegate.removeSessionCookie()
        override fun removeSessionCookies(callback: ValueCallback<Boolean>?) = delegate.removeSessionCookies(callback)
        override fun removeAllCookie() = delegate.removeAllCookie()
        override fun hasCookies(): Boolean = delegate.hasCookies()
        override fun removeExpiredCookie() = delegate.removeExpiredCookie()
        override fun flush() = delegate.flush()
    }

    private class ControlledStartup {
        private val captured = CountDownLatch(1)
        private lateinit var task: () -> Unit

        fun capture(startup: () -> Unit) {
            task = startup
            captured.countDown()
        }

        fun run() {
            assertTrue("startup was not scheduled", captured.await(1, TimeUnit.SECONDS))
            Thread(task, "link-sign-in-test-startup").apply {
                start()
                join(1_000)
                assertTrue("startup did not finish", !isAlive)
            }
        }
    }

    private open class LinkedHandle : LinkHandle {
        override fun pair(cookiesJson: ByteArray) = Unit
        override fun relink() = Unit
        override fun run() = Unit
        override fun checkHealth() = 0L
        override fun unlink() = Unit
        override fun stop() = Unit
        override fun close() = Unit
        override fun status() = """{"state":"linked"}"""
    }

    private class PairCountingHandle : LinkedHandle() {
        val pairCalls = AtomicInteger()
        override fun pair(cookiesJson: ByteArray) { pairCalls.incrementAndGet() }
    }

    private object EmptyLinkStateStorage : LinkStateStorage {
        override fun read(): ByteArray = ByteArray(0)
        override fun write(state: ByteArray) = Unit
        override fun wipe() = Unit
    }

    private companion object {
        const val CONFIG_URL = "https://messages.google.com/web/config"
        const val ACCOUNT_CHOOSER = "https://accounts.google.com/AccountChooser?continue=$CONFIG_URL"
        const val ACCOUNT_URL = "https://accounts.google.com/ServiceLogin"
        const val BLOCKED_URL = "https://evil.example/"
        const val NAVIGATION_BLOCKED = 366
        const val SUBFRAME_BLOCKED = 367
        const val LOAD_ERROR = 368
        const val HTTP_ERROR = 369
        const val RENDER_PROCESS_GONE = 370
        const val COOKIES_MISSING = 371
        val SIGN_IN_COOKIES = listOf("OSID=o", "SID=s", "HSID=h", "SSID=ss", "APISID=a", "SAPISID=sa")
    }
}
