package dev.peppy.mobile.gateway

import dev.peppy.mobile.R
import dev.peppy.mobile.testing.ComposeTestActivityRule
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ApplicationProvider
import android.content.Context
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class OwnerPromotionSheetTest {
    private val compose = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(compose)

    @Test
    fun mapsPromotionFailuresToActionableCopy() {
        assertEquals(R.string.peppy_owner_promotion_wrong_phrase, ownerPromotionError("wrong-passphrase"))
        assertEquals(R.string.peppy_owner_promotion_account_required, ownerPromotionError("account-required"))
        assertEquals(R.string.peppy_owner_promotion_limited, ownerPromotionError("promotion_limited"))
        assertEquals(R.string.peppy_owner_promotion_offline, ownerPromotionError("offline"))
        assertEquals(R.string.peppy_owner_promotion_failed, ownerPromotionError("unknown"))
    }

    @Test
    fun showsGatewayContinuityAmongInlineConsequences() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        compose.setContent {
            MaterialTheme { OwnerPromotionSheet(false, { _, _ -> error("not submitted") }, {}, {}) }
        }
        compose.onNodeWithTag("owner-promotion-consequences").assertExists()
        compose.onNodeWithText(context.getString(R.string.peppy_owner_promotion_gateway_continuity)).assertExists()
    }

    @Test
    fun readOnlyPreventsSubmittingPhrase() {
        compose.setContent {
            MaterialTheme {
                OwnerPromotionSheet(true, { _, _ -> error("must not submit") }, {}, {})
            }
        }
        compose.onNodeWithTag("owner-promotion-read-only-notice").assertExists()
        compose.onNodeWithTag("owner-promotion-read-only-notice").assertTextEquals(
            ApplicationProvider.getApplicationContext<Context>().getString(R.string.peppy_owner_promotion_read_only),
        )
        compose.onNodeWithTag("owner-promotion-passphrase-field").assertIsNotEnabled()
        compose.onNodeWithTag("owner-promotion-submit-button").assertIsNotEnabled()
    }

    @Test
    fun accountRequiredOffersSignInAndAllowsRetry() {
        val signedIn = AtomicBoolean(false)
        val promoted = AtomicBoolean(false)
        compose.setContent {
            MaterialTheme {
                OwnerPromotionSheet(
                    false,
                    { _, _ -> if (signedIn.get()) OwnerPromotionHost.Result.Promoted(false) else OwnerPromotionHost.Result.Failed("account-required") },
                    {},
                    { promoted.set(true) },
                    { signedIn.set(true); true },
                )
            }
        }
        compose.onNodeWithTag("owner-promotion-passphrase-field").performTextInput("example phrase")
        compose.onNodeWithTag("owner-promotion-submit-button").performClick()
        compose.waitUntil(5_000) { compose.onAllNodesWithTag("owner-promotion-signin-button").fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("owner-promotion-signin-button").performScrollTo().performClick()
        compose.waitUntil(5_000) { signedIn.get() }
        compose.onNodeWithTag("owner-promotion-passphrase-field").performScrollTo().performTextInput("example phrase")
        compose.onNodeWithTag("owner-promotion-submit-button").performClick()
        compose.waitUntil(5_000) { promoted.get() }
    }

    @Test
    fun failuresRenderMappedErrors() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        var phase by mutableIntStateOf(0)
        val cases = listOf(
            "wrong-passphrase" to R.string.peppy_owner_promotion_wrong_phrase,
            "promotion_limited" to R.string.peppy_owner_promotion_limited,
            "offline" to R.string.peppy_owner_promotion_offline,
        )
        compose.setContent {
            MaterialTheme {
                key(phase) {
                    OwnerPromotionSheet(false, { _, _ -> OwnerPromotionHost.Result.Failed(cases[phase].first) }, {}, {})
                }
            }
        }
        cases.forEachIndexed { index, (_, message) ->
            compose.runOnIdle { phase = index }
            compose.onNodeWithTag("owner-promotion-passphrase-field").performTextInput("example phrase")
            compose.onNodeWithTag("owner-promotion-submit-button").performClick()
            compose.waitUntil(5_000) { compose.onAllNodesWithTag("owner-promotion-error", useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty() }
            compose.onNodeWithTag("owner-promotion-error", useUnmergedTree = true).assertTextEquals(context.getString(message))
            if (index == 0) {
                compose.onNodeWithTag("owner-promotion-passphrase-field")
                    .assert(SemanticsMatcher.keyIsDefined(SemanticsProperties.Error))
            }
        }
    }

    @Test
    fun busyShowsProgressAndDisablesInput() {
        val release = CountDownLatch(1)
        try {
            compose.setContent {
                MaterialTheme {
                    OwnerPromotionSheet(false, { _, _ ->
                        release.await(5, TimeUnit.SECONDS)
                        OwnerPromotionHost.Result.Failed("offline")
                    }, {}, {})
                }
            }
            compose.onNodeWithTag("owner-promotion-passphrase-field").performTextInput("example phrase")
            compose.onNodeWithTag("owner-promotion-submit-button").performClick()
            compose.onNodeWithTag("owner-promotion-progress").assertExists()
            compose.onNodeWithTag("owner-promotion-passphrase-field").assertIsNotEnabled()
        } finally {
            release.countDown()
        }
    }

    @Test
    fun successfulPromotionInvokesCallback() {
        var promoted = false
        compose.setContent {
            MaterialTheme {
                OwnerPromotionSheet(false, { _, _ -> OwnerPromotionHost.Result.Promoted(false) }, {}, { promoted = true })
            }
        }
        compose.onNodeWithTag("owner-promotion-passphrase-field").performTextInput("example phrase")
        compose.onNodeWithTag("owner-promotion-submit-button").performClick()
        compose.waitUntil(5_000) { promoted }
        assertTrue(promoted)
    }
}
