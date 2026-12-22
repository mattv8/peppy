package dev.peppy.mobile.gateway

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import dev.peppy.mobile.R
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal fun ownerPromotionError(code: String): Int = when (code) {
    "operation_not_permitted" -> R.string.peppy_owner_promotion_read_only
    "offline" -> R.string.peppy_owner_promotion_offline
    "wrong-passphrase" -> R.string.peppy_owner_promotion_wrong_phrase
    "promotion_limited" -> R.string.peppy_owner_promotion_limited
    "device_not_eligible", "foreign_vault", "invalid_bearer", "lock-required" -> R.string.peppy_owner_promotion_ineligible
    "account-required" -> R.string.peppy_owner_promotion_account_required
    "stale_device_epoch", "admission_key_unavailable" -> R.string.peppy_owner_promotion_stale_epoch
    "secure-store-unavailable" -> R.string.peppy_owner_promotion_storage_unavailable
    else -> R.string.peppy_owner_promotion_failed
}

@Composable
internal fun OwnerPromotionSheet(
    accountReadOnly: Boolean,
    promote: suspend (CharArray, Boolean) -> OwnerPromotionHost.Result,
    onDismiss: () -> Unit,
    onPromoted: (Boolean) -> Unit,
    onSignIn: (suspend () -> Boolean)? = null,
) {
    var phrase by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    fun dismiss() {
        phrase = ""
        onDismiss()
    }
    AlertDialog(
        modifier = Modifier.testTag("owner-promotion-sheet"),
        onDismissRequest = { if (!busy) dismiss() },
        title = { Text(stringResource(R.string.peppy_owner_promotion_title)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(stringResource(R.string.peppy_owner_promotion_intro))
                Column(Modifier.testTag("owner-promotion-consequences"), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(
                        R.string.peppy_owner_promotion_manage,
                        R.string.peppy_owner_promotion_phrase_consequence,
                        R.string.peppy_owner_promotion_duration,
                        R.string.peppy_owner_promotion_gateway_continuity,
                    ).forEach { consequence ->
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text("•", Modifier.clearAndSetSemantics {})
                            Text(stringResource(consequence))
                        }
                    }
                }
                if (accountReadOnly) {
                    Text(stringResource(R.string.peppy_owner_promotion_read_only), Modifier.testTag("owner-promotion-read-only-notice"))
                }
                OutlinedTextField(
                    value = phrase,
                    onValueChange = { phrase = it },
                    modifier = Modifier.fillMaxWidth().testTag("owner-promotion-passphrase-field"),
                    label = { Text(stringResource(R.string.peppy_passphrase_field)) },
                    placeholder = { Text(stringResource(R.string.peppy_owner_promotion_prompt_hint)) },
                    enabled = !accountReadOnly && !busy,
                    isError = error == "wrong-passphrase",
                    supportingText = if (error == "wrong-passphrase") {
                        { Text(stringResource(R.string.peppy_owner_promotion_wrong_phrase), Modifier.testTag("owner-promotion-error")) }
                    } else null,
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false),
                )
                error?.takeUnless { it == "wrong-passphrase" }?.let { code ->
                    Text(
                        stringResource(ownerPromotionError(code)),
                        Modifier.testTag("owner-promotion-error").semantics { liveRegion = LiveRegionMode.Polite },
                        color = MaterialTheme.colorScheme.error,
                    )
                    if (code == "account-required" && onSignIn != null) {
                        TextButton(onClick = {
                            if (!busy) {
                                phrase = ""
                                busy = true
                                scope.launch {
                                    try {
                                        if (onSignIn()) error = null
                                    } catch (cancelled: CancellationException) {
                                        throw cancelled
                                    } catch (_: Exception) {
                                        error = "account-required"
                                    } finally {
                                        busy = false
                                    }
                                }
                            }
                        }, enabled = !busy, modifier = Modifier.testTag("owner-promotion-signin-button")) {
                            Text(stringResource(R.string.peppy_hosted_sign_in_headline))
                        }
                    }
                }
            }
        },
        confirmButton = {
            Button(
                enabled = phrase.isNotBlank() && !busy && !accountReadOnly,
                modifier = Modifier.testTag("owner-promotion-submit-button"),
                onClick = {
                    if (!busy && phrase.isNotBlank() && !accountReadOnly) {
                        val chars = phrase.toCharArray()
                        phrase = ""
                        error = null
                        busy = true
                        scope.launch(start = CoroutineStart.UNDISPATCHED) {
                            try {
                                when (val result = withContext(Dispatchers.IO) { promote(chars, accountReadOnly) }) {
                                    is OwnerPromotionHost.Result.Promoted -> onPromoted(result.alreadyOwner)
                                    is OwnerPromotionHost.Result.Failed -> error = result.code
                                }
                            } catch (cancelled: CancellationException) {
                                throw cancelled
                            } catch (_: Exception) {
                                error = "enrollment"
                            } finally {
                                chars.fill('\u0000')
                                busy = false
                            }
                        }
                    }
                },
            ) {
                if (busy) CircularProgressIndicator(Modifier.size(16.dp).testTag("owner-promotion-progress"), strokeWidth = 2.dp)
                Text(stringResource(R.string.peppy_owner_promotion_submit))
            }
        },
        dismissButton = {
            TextButton(onClick = ::dismiss, enabled = !busy, modifier = Modifier.testTag("owner-promotion-cancel-button")) {
                Text(stringResource(R.string.peppy_cancel))
            }
        },
    )
}
