use super::{CoreError, MobileBindingsError};

#[test]
fn unsynced_draft_maps_to_the_existing_retryable_conflict() {
    assert!(matches!(
        MobileBindingsError::from(CoreError::DraftNotSynced),
        MobileBindingsError::Conflict
    ));
}

#[test]
fn a_phone_rule_hold_maps_to_rule_held_and_other_invalid_requests_stay_invalid() {
    assert!(matches!(
        MobileBindingsError::from(CoreError::InvalidRequest(
            peppy_client_core::phone_rules::PHONE_RULE_HELD_REASON
        )),
        MobileBindingsError::RuleHeld
    ));
    assert!(matches!(
        MobileBindingsError::from(CoreError::InvalidRequest("invalid command id")),
        MobileBindingsError::InvalidRequest
    ));
}

#[test]
fn a_group_link_hold_maps_to_rule_held() {
    assert!(matches!(
        MobileBindingsError::from(CoreError::InvalidRequest(
            "held for the phone linked to this group"
        )),
        MobileBindingsError::RuleHeld
    ));
}
