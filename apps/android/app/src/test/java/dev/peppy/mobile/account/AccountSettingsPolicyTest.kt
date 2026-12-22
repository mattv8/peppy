package dev.peppy.mobile.account

import org.junit.Assert.*
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test


class AccountSettingsPolicyTest {
    @Test fun ownerPromotionRequiresEligibleDeviceAndCapability() {
        assertTrue(AccountSettingsPolicy.canPromoteOwner("gateway", false, true, true))
        assertTrue(AccountSettingsPolicy.canPromoteOwner("device", false, true, true))
        assertFalse(AccountSettingsPolicy.canPromoteOwner(null, false, true, true))
        assertFalse(AccountSettingsPolicy.canPromoteOwner("owner", false, true, true))
        assertFalse(AccountSettingsPolicy.canPromoteOwner("gateway", true, true, true))
        assertFalse(AccountSettingsPolicy.canPromoteOwner("gateway", false, false, true))
        assertFalse(AccountSettingsPolicy.canPromoteOwner("gateway", false, true, false))
    }
    @Test fun addPhoneRequiresOwnerRoleAndHostEligibility() {
        assertTrue(AccountSettingsPolicy.canAddPhone("owner", true))
        assertFalse(AccountSettingsPolicy.canAddPhone("gateway", true))
        assertFalse(AccountSettingsPolicy.canAddPhone("owner", false))
    }
}
