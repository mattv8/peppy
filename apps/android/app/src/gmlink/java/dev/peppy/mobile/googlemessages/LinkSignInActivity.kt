package dev.peppy.mobile.googlemessages

import android.content.Intent
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.drawable.ColorDrawable
import android.os.Bundle
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import dev.peppy.mobile.R
import java.io.ByteArrayInputStream
import java.util.concurrent.atomic.AtomicBoolean

class LinkSignInActivity : AppCompatActivity() {
    private val cookiesCaptured = AtomicBoolean(false)
    private val teardownStarted = AtomicBoolean(false)
    private val handoffCancelled = AtomicBoolean(false)
    private var webView: WebView? = null
    private var pendingCookies: FilteredCookies? = null
    private var signInLease: LinkSignInRuntime.Lease? = null
    private val lifecycleLock = Any()
    private var destroyed = false
    private var startupReady = false
    private lateinit var palette: SignInPalette
    private var screen: Screen = Screen.Status(R.string.peppy_google_messages_link_signin_loading)
    private var signInViews: SignInScreenViews? = null
    private var currentHost = INITIAL_HOST
    private var currentProgress = PROGRESS_COMPLETE
    private var blockedNoticeVisible = false
    private var mainFrameError = false
    private var blockedDiagnosticRecordedForPage = false
    private var activePageUrl: String? = null
    private var pendingStartOver = false
    private var awaitingPageStart = false
    private var clearHistoryArmed = false
    private var lastNightMode = 0
    private var lastFontScale = 0f
    private var lastStackedNotice = false

    private sealed interface Screen {
        data class Status(val textRes: Int) : Screen
        object SignIn : Screen
        data class Error(val messageRes: Int) : Screen
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        palette = signInPalette(resources.configuration)
        lastNightMode = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        lastFontScale = resources.configuration.fontScale
        lastStackedNotice = shouldStackNoticeActions(resources.configuration)
        applyWindowAppearance()
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (isFinishing || teardownStarted.get()) return
                if (pendingCookies != null) {
                    handoffCancelled.set(true)
                    wipe { finishWith(OUTCOME_CANCELLED) }
                } else if (!ownsReadyLease()) finishWith(OUTCOME_CANCELLED)
                else if (webView?.takeIf { it.parent != null }?.canGoBack() == true) webView?.goBack()
                else wipe { finishWith(OUTCOME_CANCELLED) }
            }
        })
        window.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
        WebView.setWebContentsDebuggingEnabled(false)
        render()
        launchStartup {
            synchronized(lifecycleLock) { if (destroyed) return@launchStartup }
            val lease = LinkSignInRuntime.acquireLease() ?: run {
                runOnUiThread { finishWith(OUTCOME_BLOCKED) }
                return@launchStartup
            }
            synchronized(lifecycleLock) {
                if (destroyed) {
                    LinkSignInRuntime.releaseLease(lease)
                    return@launchStartup
                }
                signInLease = lease
            }
            if (!awaitSignInReady()) {
                runOnUiThread { wipe { finishWith(OUTCOME_BLOCKED) } }
                return@launchStartup
            }
            synchronized(lifecycleLock) {
                if (destroyed) {
                    LinkSignInRuntime.releaseLease(lease)
                    return@launchStartup
                }
                startupReady = true
            }
            val opened = LinkRuntime.handle(applicationContext)
            val status = (opened as? LinkOpenResult.Open)?.handle
                ?.let { handle -> runCatching { LinkStatus.parse(handle.status()) }.getOrNull() }
            runOnUiThread {
                if (!LinkSignInRuntime.ownsLease(lease) || isFinishing || isDestroyed) return@runOnUiThread
                if (status?.state !in PAIRABLE_STATES) wipe { finishWith(OUTCOME_ERROR) } else initializeWebView()
            }
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val nightMode = newConfig.uiMode and Configuration.UI_MODE_NIGHT_MASK
        val stacked = shouldStackNoticeActions(newConfig)
        val nightChanged = nightMode != lastNightMode
        val rebuild = nightChanged || newConfig.fontScale != lastFontScale || stacked != lastStackedNotice
        lastNightMode = nightMode
        lastFontScale = newConfig.fontScale
        lastStackedNotice = stacked
        if (nightChanged) {
            palette = signInPalette(newConfig)
            applyWindowAppearance()
            webView?.setBackgroundColor(palette.webBackdrop)
        }
        if (rebuild) render()
    }

    private fun launchStartup(task: () -> Unit) {
        linkSignInDeps(applicationContext).startupExecutor(task)
    }

    private fun awaitSignInReady(): Boolean = linkSignInDeps(applicationContext).awaitSignInReady(applicationContext)

    private fun cookieManager(): CookieManager = linkSignInDeps(applicationContext).cookieManager()

    private fun applyWindowAppearance() {
        window.setBackgroundDrawable(ColorDrawable(palette.chrome))
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !palette.dark
            isAppearanceLightNavigationBars = !palette.dark
        }
    }

    private fun initializeWebView() {
        if (!ownsReadyLease() || LinkSignInRuntime.isSignInBlocked()) return
        val owner = signInLease ?: return
        if (!LinkSignInRuntime.markWebAccess(owner)) return
        val cookies = cookieManager()
        if (cookies.hasCookies()) {
            wipe { finishWith(OUTCOME_ERROR) }
            return
        }
        val view = createSignInWebView(cookies)
        webView = view
        showScreen(Screen.SignIn)
        view.loadUrl(ACCOUNT_CHOOSER)
    }

    private fun createSignInWebView(cookies: CookieManager): WebView = WebView(this).apply {
        id = R.id.google_messages_link_signin_webview
        setBackgroundColor(palette.webBackdrop)
        cookies.setAcceptCookie(true)
        cookies.setAcceptThirdPartyCookies(this, true)
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.allowFileAccess = false
        settings.allowContentAccess = false
        webViewClient = signInClient(cookies)
        webChromeClient = signInChromeClient()
    }

    private fun signInClient(cookies: CookieManager) = object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            if (view !== webView || !canInteractWithSignIn() || screen != Screen.SignIn) return true
            val url = request.url.toString()
            if (!request.isForMainFrame) {
                if (NavigationAllowlist.permitsSubframe(url)) return false
                LinkRuntimeEventSink.record("signin", "subframe_blocked", 0)
                return true
            }
            if (NavigationAllowlist.permits(url)) return false
            handleBlockedMainFrameNavigation()
            return true
        }

        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            val url = request.url.toString()
            if (!request.isForMainFrame) {
                return if (NavigationAllowlist.blocksSubresource(url)) blockedResponse() else null
            }
            if (NavigationAllowlist.permits(url)) return null
            runOnUiThread {
                if (webView === view && canInteractWithSignIn() && screen == Screen.SignIn) handleBlockedMainFrameNavigation()
            }
            return blockedResponse()
        }

        override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
            if (view !== webView || !canInteractWithSignIn() || screen != Screen.SignIn) return
            awaitingPageStart = false
            activePageUrl = url
            if (pendingStartOver) {
                pendingStartOver = false
                clearHistoryArmed = true
            }
            mainFrameError = false
            blockedDiagnosticRecordedForPage = false
            blockedNoticeVisible = false
            NavigationAllowlist.displayHost(url).takeIf { it.isNotEmpty() }?.let { currentHost = it }
            currentProgress = 0
            refreshSignInChrome()
        }

        override fun onPageFinished(view: WebView, url: String) {
            if (view !== webView || !canInteractWithSignIn() || screen != Screen.SignIn) return
            // A finish for a page that is no longer the active one (stale or superseded) must not touch history or capture cookies.
            // Until the replacement page starts after Start over, Reload or Try again, every finish is stale.
            if (awaitingPageStart || pendingStartOver || (activePageUrl != null && url != activePageUrl)) return
            if (clearHistoryArmed) {
                clearHistoryArmed = false
                view.clearHistory()
            }
            if (!mainFrameError && NavigationAllowlist.isConfig(url) && cookiesCaptured.compareAndSet(false, true)) {
                readCookiesAndPair(cookies.getCookie(CONFIG_URL).orEmpty())
            }
        }

        // The error details are never shown, so the parameter stays nullable for callers that cannot build a WebResourceError.
        override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError?) {
            if (view !== webView || screen != Screen.SignIn || !canInteractWithSignIn()) return
            if (request.isForMainFrame) {
                mainFrameError = true
                LinkRuntimeEventSink.record("signin", "load_error", 0)
                showLoadError(R.string.peppy_google_messages_link_signin_load_error)
            }
        }

        override fun onReceivedHttpError(view: WebView, request: WebResourceRequest, errorResponse: WebResourceResponse) {
            if (view !== webView || screen != Screen.SignIn || !canInteractWithSignIn()) return
            if (request.isForMainFrame &&
                errorResponse.statusCode >= HTTP_ERROR_STATUS &&
                NavigationAllowlist.isConfig(request.url.toString())
            ) {
                mainFrameError = true
                LinkRuntimeEventSink.record("signin", "http_error", 0)
                showLoadError(R.string.peppy_google_messages_link_signin_server_error)
            }
        }

        // The detail is not read, so the parameter stays nullable for callers that cannot build one.
        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail?): Boolean {
            val wasCurrent = webView === view
            if (wasCurrent) webView = null
            destroyFailedWebView(view)
            if (!wasCurrent || !canInteractWithSignIn()) return true
            LinkRuntimeEventSink.record("signin", "render_process_gone", 0)
            showLoadError(R.string.peppy_google_messages_link_signin_page_closed)
            return true
        }
    }

    private fun signInChromeClient() = object : WebChromeClient() {
        override fun onProgressChanged(view: WebView, newProgress: Int) {
            if (view !== webView || !canInteractWithSignIn() || screen != Screen.SignIn) return
            currentProgress = newProgress
            refreshSignInChrome()
        }
    }

    private fun readCookiesAndPair(header: String) {
        val cookies = runCatching { CookieFilter.required(header) }.getOrElse {
            LinkRuntimeEventSink.record("signin", "cookies_missing", 0)
            wipe { finishWith(OUTCOME_COOKIES_MISSING) }
            return
        }
        pendingCookies = cookies
        showScreen(Screen.Status(R.string.peppy_google_messages_link_signin_finishing))
        wipe { startPairing() }
    }

    private fun showLoadError(messageRes: Int) = showScreen(Screen.Error(messageRes))

    private fun showScreen(next: Screen) {
        screen = next
        render()
    }

    private fun render() {
        val focusedId = window.decorView.findFocus()?.id?.takeIf { it != View.NO_ID }
        detachWebView()
        signInViews = null
        val content = when (val current = screen) {
            is Screen.Status -> buildStatusView(this, palette, getString(current.textRes))
            is Screen.Error -> buildErrorView(
                this,
                palette,
                getString(current.messageRes),
                onTryAgain = ::tryAgain,
                onCancel = { wipe { finishWith(OUTCOME_CANCELLED) } },
            )
            Screen.SignIn -> buildSignInScreen()
        }
        setContentView(content)
        ViewCompat.requestApplyInsets(content)
        refreshSignInChrome()
        restoreFocus(content, focusedId)
    }

    private fun restoreFocus(content: View, focusedId: Int?) {
        if (screen is Screen.Error) {
            val errorButtons = setOf(R.id.google_messages_link_signin_error_cancel, R.id.google_messages_link_signin_error_retry)
            val target = focusedId?.takeIf { it in errorButtons } ?: R.id.google_messages_link_signin_error_retry
            content.findViewById<View>(target)?.requestFocus()
        } else if (focusedId != null) {
            content.findViewById<View>(focusedId)?.requestFocus()
        }
    }

    private fun buildSignInScreen(): View {
        val live = webView ?: return buildStatusView(this, palette, getString(R.string.peppy_google_messages_link_signin_loading))
        val views = buildSignInView(this, palette, live, signInActions())
        // views is the only sign-in hierarchy; render() clears the previous one before calling this.
        signInViews = views
        return views.root
    }

    private fun signInActions() = SignInActions(
        onReload = ::reloadSignIn,
        onStartOver = ::startOverSignIn,
        onDismissNotice = ::dismissBlockedNotice,
        onCancel = { wipe { finishWith(OUTCOME_CANCELLED) } },
    )

    private fun refreshSignInChrome() {
        val views = signInViews ?: return
        views.host.text = currentHost
        views.host.contentDescription = getString(R.string.peppy_google_messages_link_signin_host_description, currentHost)
        views.progress.setProgress(currentProgress, true)
        views.progress.visibility = if (currentProgress >= PROGRESS_COMPLETE) View.INVISIBLE else View.VISIBLE
        views.notice.visibility = if (blockedNoticeVisible) View.VISIBLE else View.GONE
    }

    private fun showBlockedNotice() {
        blockedNoticeVisible = true
        val views = signInViews ?: return
        // Re-assigning the text makes TalkBack announce the live region again on a repeat block.
        views.noticeText.text = getString(R.string.peppy_google_messages_link_signin_blocked_notice)
        views.notice.visibility = View.VISIBLE
    }

    private fun handleBlockedMainFrameNavigation() {
        if (!blockedDiagnosticRecordedForPage) {
            blockedDiagnosticRecordedForPage = true
            LinkRuntimeEventSink.record("signin", "navigation_blocked", 0)
        }
        showBlockedNotice()
    }

    private fun hideBlockedNotice() {
        blockedNoticeVisible = false
        signInViews?.notice?.visibility = View.GONE
    }

    private fun dismissBlockedNotice() {
        hideBlockedNotice()
        webView?.requestFocus()
    }

    private fun canInteractWithSignIn(): Boolean =
        ownsReadyLease() && !teardownStarted.get() && !cookiesCaptured.get() && pendingCookies == null && !isFinishing && !isDestroyed

    private fun reloadSignIn() {
        val current = webView ?: return
        if (!canInteractWithSignIn() || screen != Screen.SignIn) return
        hideBlockedNotice()
        mainFrameError = false
        blockedDiagnosticRecordedForPage = false
        resetPageTracking()
        if (current.url.isNullOrBlank()) current.loadUrl(ACCOUNT_CHOOSER) else current.reload()
        current.requestFocus()
    }

    private fun startOverSignIn() {
        val current = webView ?: return
        if (!canInteractWithSignIn() || screen != Screen.SignIn) return
        hideBlockedNotice()
        mainFrameError = false
        blockedDiagnosticRecordedForPage = false
        pendingStartOver = true
        awaitingPageStart = true
        activePageUrl = null
        clearHistoryArmed = false
        current.loadUrl(ACCOUNT_CHOOSER)
        current.requestFocus()
    }

    private fun tryAgain() {
        if (!canInteractWithSignIn()) return
        val current = webView ?: createSignInWebView(cookieManager()).also { webView = it }
        mainFrameError = false
        blockedDiagnosticRecordedForPage = false
        blockedNoticeVisible = false
        currentProgress = 0
        resetPageTracking()
        showScreen(Screen.SignIn)
        current.loadUrl(ACCOUNT_CHOOSER)
    }

    private fun resetPageTracking() {
        pendingStartOver = false
        awaitingPageStart = true
        clearHistoryArmed = false
        activePageUrl = null
    }

    private fun startPairing() {
        if (handoffCancelled.get()) {
            pendingCookies = null
            releaseLease()
            return finishWith(OUTCOME_CANCELLED)
        }
        val cookies = pendingCookies ?: return finishWith(OUTCOME_ERROR)
        val attempt = LinkSignInRuntime.beginPairing() ?: run {
            pendingCookies = null
            releaseLease()
            finishWith(OUTCOME_ERROR)
            return
        }
        GoogleMessagesLinkService.start(this)
        val queued = LinkSignInRuntime.executePairing(attempt, linkSignInDeps(applicationContext).pairingExecutor) {
            try {
                if (!LinkRuntime.recordPreStart(applicationContext, attempt.token)) {
                    LinkRuntimeEventSink.record("link", "persist_failed", 0)
                    return@executePairing
                }
                LinkRuntime.acquirePairingLease(applicationContext, attempt.token)?.handle?.pair(CookieFilter.json(cookies))
            } catch (_: Exception) {
                LinkRuntimeEventSink.record("link", "pair_failed", 0)
            } finally {
                pendingCookies = null
            }
        }
        if (!queued) LinkSignInRuntime.finishPairing(attempt)
        releaseLease()
        finishWith(if (queued) OUTCOME_PAIRING_STARTED else OUTCOME_ERROR)
    }

    private fun wipe(after: () -> Unit) {
        val owner = signInLease ?: return finishWith(OUTCOME_CANCELLED)
        if (!startupReady || !LinkSignInRuntime.ownsLease(owner)) {
            releaseLease()
            if (!destroyed) after()
            return
        }
        if (!LinkSignInRuntime.beginCleanup(owner)) {
            if (!LinkSignInRuntime.hasWebAccess(owner)) {
                releaseLease()
                if (!destroyed) after()
            }
            return
        }
        if (!teardownStarted.compareAndSet(false, true)) return
        destroyWebView()
        val cookies = cookieManager()
        cookies.removeAllCookies {
            if (!LinkSignInRuntime.mayRunCleanup(owner)) return@removeAllCookies
            cookies.flush()
            WebStorage.getInstance().deleteAllData()
            LinkSignInRuntime.completeCleanup(owner, true)
            signInLease = null
            if (!isFinishing && !isDestroyed) after()
        }
    }

    private fun detachWebView() {
        val current = webView ?: return
        (current.parent as? ViewGroup)?.removeView(current)
    }

    private fun destroyWebView() {
        val current = webView ?: return
        webView = null
        (current.parent as? ViewGroup)?.removeView(current)
        current.clearHistory()
        current.destroy()
    }

    private fun destroyFailedWebView(failed: WebView) {
        (failed.parent as? ViewGroup)?.removeView(failed)
        failed.destroy()
    }

    override fun onDestroy() {
        pendingCookies = null
        synchronized(lifecycleLock) { destroyed = true }
        if (signInLease?.let(LinkSignInRuntime::hasWebAccess) == true && ownsLease()) wipe {}
        else releaseLease()
        super.onDestroy()
    }

    private fun releaseLease() {
        synchronized(lifecycleLock) {
            signInLease?.let(LinkSignInRuntime::releaseLease)
            signInLease = null
        }
    }

    private fun ownsLease(): Boolean = synchronized(lifecycleLock) { startupReady && LinkSignInRuntime.ownsLease(signInLease) }

    private fun ownsReadyLease(): Boolean = synchronized(lifecycleLock) { !destroyed && startupReady && LinkSignInRuntime.ownsLease(signInLease) }

    private fun finishWith(outcome: String) {
        setResult(RESULT_OK, Intent().putExtra(EXTRA_OUTCOME, outcome))
        finish()
    }

    private fun blockedResponse() = WebResourceResponse("text/plain", "utf-8", ByteArrayInputStream(ByteArray(0)))

    private companion object {
        const val EXTRA_OUTCOME = "dev.peppy.mobile.googlemessages.outcome"
        const val OUTCOME_CANCELLED = "cancelled"
        const val OUTCOME_BLOCKED = "blocked"
        const val OUTCOME_COOKIES_MISSING = "cookies_missing"
        const val OUTCOME_ERROR = "error"
        const val OUTCOME_PAIRING_STARTED = "pairing_started"
        const val CONFIG_URL = "https://messages.google.com/web/config"
        const val ACCOUNT_CHOOSER = "https://accounts.google.com/AccountChooser?continue=$CONFIG_URL"
        const val INITIAL_HOST = "accounts.google.com"
        const val PROGRESS_COMPLETE = 100
        const val HTTP_ERROR_STATUS = 400
        val PAIRABLE_STATES = setOf("unlinked", "signed_out")
    }
}
