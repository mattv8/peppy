package dev.peppy.mobile.googlemessages

import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ClipDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
import android.graphics.drawable.RippleDrawable
import android.graphics.drawable.StateListDrawable
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.widget.TooltipCompat
import androidx.appcompat.widget.AppCompatButton
import androidx.compose.ui.graphics.toArgb
import androidx.core.graphics.ColorUtils
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import dev.peppy.mobile.R
import dev.peppy.mobile.ui.theme.PeppyTokens
import kotlin.math.roundToInt

internal class SignInPalette(val dark: Boolean) {
    private val tokens = if (dark) PeppyTokens.Dark else PeppyTokens.Light
    val chrome = tokens.surfaceChrome.toArgb()
    val webBackdrop = tokens.surfaceEditor.toArgb()
    val title = tokens.textStrong.toArgb()
    val body = tokens.textPrimary.toArgb()
    val secondary = tokens.textSecondary.toArgb()
    val divider = tokens.border.toArgb()
    val outline = tokens.borderStrong.toArgb()
    val press = tokens.surfaceActive.toArgb()
    val accent = tokens.accent.toArgb()
    val primary = tokens.primary.toArgb()
    val onPrimary = tokens.primaryText.toArgb()
    val focusRing = tokens.focusRing.toArgb()
    val errorText = tokens.errorText.toArgb()
    val noticeBackground = tokens.warningSurface.toArgb()
    val noticeBorder = tokens.warningBorder.toArgb()
    val noticeText = tokens.warningText.toArgb()
}

internal fun signInPalette(configuration: Configuration): SignInPalette =
    SignInPalette((configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES)

internal fun shouldStackNoticeActions(configuration: Configuration): Boolean =
    configuration.fontScale > 1.15f || configuration.screenWidthDp in 1..359

internal class SignInActions(
    val onReload: () -> Unit,
    val onStartOver: () -> Unit,
    val onDismissNotice: () -> Unit,
    val onCancel: () -> Unit,
)

/** Views the activity refreshes as page state changes. The WebView itself is owned by the activity. */
internal class SignInScreenViews(
    val root: View,
    val host: TextView,
    val progress: ProgressBar,
    val notice: View,
    val noticeText: TextView,
)

internal fun buildSignInView(
    context: Context,
    palette: SignInPalette,
    webView: View,
    actions: SignInActions,
): SignInScreenViews {
    val title = TextView(context).apply {
        text = context.getString(R.string.peppy_google_messages_link_signin_title)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
        setTypeface(Typeface.DEFAULT_BOLD)
        setTextColor(palette.title)
        maxLines = 2
        ViewCompat.setAccessibilityHeading(this, true)
    }
    val host = TextView(context).apply {
        id = R.id.google_messages_link_signin_host
        text = "accounts.google.com"
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
        setTextColor(palette.secondary)
        maxLines = 1
        ellipsize = TextUtils.TruncateAt.MIDDLE
        setHorizontallyScrolling(false)
    }
    val titleBlock = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, context.dp(8), 0, context.dp(8))
        addView(title)
        addView(host, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(4) })
    }
    val reload = iconButton(context, palette, R.drawable.ic_google_messages_link_reload, R.string.peppy_google_messages_link_signin_reload, actions.onReload)
        .apply { id = R.id.google_messages_link_signin_reload }
    val startOver = iconButton(context, palette, R.drawable.ic_google_messages_link_start_over, R.string.peppy_google_messages_link_signin_start_over, actions.onStartOver)
        .apply { id = R.id.google_messages_link_signin_start_over }
    val header = LinearLayout(context).apply {
        id = R.id.google_messages_link_signin_header
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = context.dp(64)
        setPaddingRelative(context.dp(16), 0, context.dp(4), 0)
        addView(titleBlock, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        addView(reload, LinearLayout.LayoutParams(context.dp(48), context.dp(48)))
        addView(startOver, LinearLayout.LayoutParams(context.dp(48), context.dp(48)).apply { marginStart = context.dp(8) })
    }
    val progress = ProgressBar(context, null, android.R.attr.progressBarStyleHorizontal).apply {
        id = R.id.google_messages_link_signin_progress
        isIndeterminate = false
        max = 100
        progress = 0
        progressDrawable = signInProgressDrawable(palette)
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        visibility = View.INVISIBLE
    }
    val noticeText = TextView(context).apply {
        id = R.id.google_messages_link_signin_notice_text
        text = context.getString(R.string.peppy_google_messages_link_signin_blocked_notice)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        setLineSpacing(context.dp(2).toFloat(), 1f)
        setTextColor(palette.noticeText)
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    val noticePress = ColorUtils.setAlphaComponent(palette.noticeText, NOTICE_PRESS_ALPHA)
    val noticeStartOver = textButton(
        context, R.string.peppy_google_messages_link_signin_start_over, actions.onStartOver,
        textColor = palette.noticeText, pressColor = noticePress, focusColor = palette.noticeText,
    ).apply { id = R.id.google_messages_link_signin_notice_start_over }
    val noticeDismiss = textButton(
        context, R.string.peppy_google_messages_link_signin_dismiss, actions.onDismissNotice,
        textColor = palette.noticeText, pressColor = noticePress, focusColor = palette.noticeText,
    ).apply { id = R.id.google_messages_link_signin_notice_dismiss }
    val stacked = shouldStackNoticeActions(context.resources.configuration)
    val noticeActions = LinearLayout(context).apply {
        orientation = if (stacked) LinearLayout.VERTICAL else LinearLayout.HORIZONTAL
        gravity = Gravity.END
        addView(noticeStartOver, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
            if (stacked) bottomMargin = context.dp(4) else marginEnd = context.dp(8)
        })
        addView(noticeDismiss, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT))
    }
    val noticeContent = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(context.dp(16), context.dp(12), context.dp(16), context.dp(12))
        addView(noticeText, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(noticeActions, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(8) })
    }
    val notice = LinearLayout(context).apply {
        id = R.id.google_messages_link_signin_notice
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(palette.noticeBackground)
        visibility = View.GONE
        addView(noticeContent, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(divider(context, palette.noticeBorder), LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, context.dp(1)))
    }
    val cancel = textButton(
        context, R.string.peppy_cancel, actions.onCancel,
        textColor = palette.title, pressColor = palette.press, focusColor = palette.focusRing, stroke = palette.outline,
    ).apply { id = R.id.google_messages_link_signin_cancel }
    val bottomBar = LinearLayout(context).apply {
        id = R.id.google_messages_link_signin_bottom_bar
        orientation = LinearLayout.VERTICAL
        addView(divider(context, palette.divider), LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, context.dp(1)))
        addView(
            FrameLayout(context).apply {
                setPadding(context.dp(16), context.dp(8), context.dp(16), context.dp(8))
                addView(cancel, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT))
            },
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT),
        )
    }
    val root = LinearLayout(context).apply {
        id = R.id.google_messages_link_signin_root
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(palette.chrome)
        addView(header, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(progress, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, context.dp(3)))
        addView(notice, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(webView, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f))
        addView(bottomBar, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
    }.padForSystemBars(hideWhenImeVisible = bottomBar)
    return SignInScreenViews(root, host, progress, notice, noticeText)
}

internal fun buildErrorView(
    context: Context,
    palette: SignInPalette,
    message: String,
    onTryAgain: () -> Unit,
    onCancel: () -> Unit,
): View {
    val title = TextView(context).apply {
        id = R.id.google_messages_link_signin_error_title
        text = context.getString(R.string.peppy_google_messages_link_signin_error_title)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
        setTypeface(Typeface.DEFAULT_BOLD)
        setTextColor(palette.title)
        ViewCompat.setAccessibilityHeading(this, true)
    }
    val body = TextView(context).apply {
        id = R.id.google_messages_link_signin_error_message
        this.text = message
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        setLineSpacing(context.dp(4).toFloat(), 1f)
        setTextColor(palette.errorText)
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    val retry = textButton(
        context, R.string.peppy_try_again, onTryAgain,
        textColor = palette.onPrimary, pressColor = ColorUtils.setAlphaComponent(palette.onPrimary, PRIMARY_PRESS_ALPHA),
        focusColor = palette.onPrimary, fill = palette.primary,
    ).apply { id = R.id.google_messages_link_signin_error_retry }
    val cancel = textButton(
        context, R.string.peppy_cancel, onCancel,
        textColor = palette.title, pressColor = palette.press, focusColor = palette.focusRing, stroke = palette.outline,
    ).apply { id = R.id.google_messages_link_signin_error_cancel }
    val sidePad = maxOf(context.dp(24), (context.resources.displayMetrics.widthPixels - context.dp(480)) / 2)
    val column = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(sidePad, context.dp(24), sidePad, context.dp(24))
        addView(title, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        addView(body, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(8) })
        addView(retry, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(24) })
        addView(cancel, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(12) })
    }
    val scroll = ScrollView(context).apply {
        isFillViewport = true
        addView(column, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT))
    }
    return FrameLayout(context).apply {
        id = R.id.google_messages_link_signin_error
        setBackgroundColor(palette.chrome)
        addView(scroll, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        ViewCompat.setAccessibilityPaneTitle(this, title.text)
    }.padForSystemBars()
}

internal fun buildStatusView(context: Context, palette: SignInPalette, text: String): View {
    val spinner = ProgressBar(context).apply {
        isIndeterminate = true
        indeterminateTintList = ColorStateList.valueOf(palette.accent)
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }
    val label = TextView(context).apply {
        id = R.id.google_messages_link_signin_loading
        this.text = text
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        setTextColor(palette.body)
        gravity = Gravity.CENTER
        accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }
    val column = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER
        setPadding(context.dp(32), context.dp(32), context.dp(32), context.dp(32))
        addView(spinner, LinearLayout.LayoutParams(context.dp(40), context.dp(40)))
        addView(label, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { topMargin = context.dp(16) })
    }
    return FrameLayout(context).apply {
        id = R.id.google_messages_link_signin_status
        setBackgroundColor(palette.chrome)
        addView(column, FrameLayout.LayoutParams(FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER))
    }.padForSystemBars()
}

private fun signInProgressDrawable(palette: SignInPalette): LayerDrawable {
    val track = GradientDrawable().apply { setColor(palette.divider) }
    val fill = ClipDrawable(
        GradientDrawable().apply { setColor(palette.accent) },
        Gravity.START,
        ClipDrawable.HORIZONTAL,
    )
    val layers: Array<Drawable> = arrayOf(track, fill)
    return LayerDrawable(layers).apply {
        setId(0, android.R.id.background)
        setId(1, android.R.id.progress)
    }
}

private fun divider(context: Context, color: Int): View = View(context).apply { setBackgroundColor(color) }

private fun iconButton(
    context: Context,
    palette: SignInPalette,
    icon: Int,
    labelRes: Int,
    onClick: () -> Unit,
): ImageButton {
    val label = context.getString(labelRes)
    return ImageButton(context).apply {
        setImageResource(icon)
        imageTintList = ColorStateList.valueOf(palette.body)
        scaleType = ImageView.ScaleType.CENTER
        contentDescription = label
        TooltipCompat.setTooltipText(this, label)
        background = styledBackground(context, fill = null, stroke = null, cornerDp = 24, pressColor = palette.press, focusColor = palette.focusRing)
        isFocusable = true
        isClickable = true
        setOnClickListener { onClick() }
    }
}

private fun textButton(
    context: Context,
    labelRes: Int,
    onClick: () -> Unit,
    textColor: Int,
    pressColor: Int,
    focusColor: Int,
    fill: Int? = null,
    stroke: Int? = null,
): Button = AppCompatButton(context).apply {
    text = context.getString(labelRes)
    setTextColor(textColor)
    setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
    setTypeface(Typeface.DEFAULT_BOLD)
    setAllCaps(false)
    minHeight = context.dp(48)
    minWidth = context.dp(64)
    stateListAnimator = null
    background = styledBackground(context, fill, stroke, cornerDp = 8, pressColor = pressColor, focusColor = focusColor)
    isFocusable = true
    isClickable = true
    setOnClickListener { onClick() }
}

/** Rounded fill and outline, with a 2dp focus stroke and a ripple. Shared by every sign-in control. */
private fun styledBackground(
    context: Context,
    fill: Int?,
    stroke: Int?,
    cornerDp: Int,
    pressColor: Int,
    focusColor: Int,
): Drawable {
    val radius = context.dp(cornerDp).toFloat()
    fun shape(fillColor: Int?, outlineColor: Int?, outlineWidthDp: Int): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = radius
        setColor(fillColor ?: Color.TRANSPARENT)
        if (outlineColor != null) setStroke(context.dp(outlineWidthDp), outlineColor)
    }
    val content = StateListDrawable().apply {
        addState(intArrayOf(android.R.attr.state_focused), shape(fill, focusColor, 2))
        addState(intArrayOf(), shape(fill, stroke, 1))
    }
    val mask = shape(Color.WHITE, null, 0)
    return RippleDrawable(ColorStateList.valueOf(pressColor), content, mask)
}

private fun Context.dp(value: Int): Int =
    TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value.toFloat(), resources.displayMetrics).roundToInt()

private fun <T : View> T.padForSystemBars(hideWhenImeVisible: View? = null): T {
    val base = intArrayOf(paddingLeft, paddingTop, paddingRight, paddingBottom)
    ViewCompat.setOnApplyWindowInsetsListener(this) { view, insets ->
        val bars = insets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime(),
        )
        view.setPadding(base[0] + bars.left, base[1] + bars.top, base[2] + bars.right, base[3] + bars.bottom)
        hideWhenImeVisible?.visibility = if (insets.isVisible(WindowInsetsCompat.Type.ime())) View.GONE else View.VISIBLE
        insets
    }
    return this
}

private const val NOTICE_PRESS_ALPHA = 41
private const val PRIMARY_PRESS_ALPHA = 56
