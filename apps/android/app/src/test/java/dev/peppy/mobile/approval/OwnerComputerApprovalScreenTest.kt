package dev.peppy.mobile.approval

import android.content.Context
import androidx.compose.material3.Text
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.test.core.app.ApplicationProvider
import dev.peppy.mobile.R
import dev.peppy.mobile.testing.ComposeTestActivityRule
import org.junit.Rule
import org.junit.Test
import org.junit.rules.RuleChain
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class OwnerComputerApprovalScreenTest {
    private val compose = createComposeRule()
    @get:Rule val rules: RuleChain = RuleChain.outerRule(ComposeTestActivityRule()).around(compose)

    @Test fun wrongPhraseRendersMismatchMessage() {
        val message = ApplicationProvider.getApplicationContext<Context>().getString(R.string.peppy_owner_phone_error_wrong_passphrase)
        compose.setContent { Text(ownerComputerError("wrong-passphrase")) }
        compose.onNodeWithText(message).assertExists()
    }
}
