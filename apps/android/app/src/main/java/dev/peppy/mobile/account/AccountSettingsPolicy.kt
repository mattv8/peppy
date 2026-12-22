package dev.peppy.mobile.account


/** Authorization checks used by the Account navigation rows. */
internal object AccountSettingsPolicy {
    fun canAddPhone(role: String, hostAllowsAddPhone: Boolean) = hostAllowsAddPhone && role == "owner"
    fun canPromoteOwner(role: String?, revoked: Boolean, keysReady: Boolean, ownerPromotionSupported: Boolean): Boolean =
        !revoked && role != null && role != "owner" && keysReady && ownerPromotionSupported
}
