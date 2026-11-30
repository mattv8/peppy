package dev.peppy.mobile

import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import dev.peppy.mobile.enrollment.WelcomeDestination
import dev.peppy.mobile.testing.ComposeTestActivityRule
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class HostedEnrollmentRouteTest {
    private val composeRule = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(composeRule)

    @Test
    fun statusChangeKeepsOwnedRouteUntilExitAndDoesNotReopenIt() {
        var destination by mutableStateOf(WelcomeDestination.HOSTED_ENROLLMENT)
        var enrolled by mutableStateOf(false)
        composeRule.setContent {
            val owned = rememberHostedRouteOwned(destination, enrolled)
            Text("route", Modifier.testTag(if (owned) "hosted" else "main"))
        }
        composeRule.onNodeWithTag("hosted").assertIsDisplayed()
        composeRule.runOnIdle { enrolled = true }
        composeRule.onNodeWithTag("hosted").assertIsDisplayed()
        composeRule.runOnIdle { destination = WelcomeDestination.HOSTED }
        composeRule.onNodeWithTag("main").assertIsDisplayed()
        composeRule.runOnIdle { destination = WelcomeDestination.HOSTED_ENROLLMENT }
        composeRule.onNodeWithTag("main").assertIsDisplayed()
    }
}
