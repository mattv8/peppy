//! Phone rules: fixed, bounded rule sets that a desktop plugin writes for a gateway phone, and the
//! records that carry the gateway's capability, state and matches back. Evaluation on the gateway
//! is built on these records.

pub mod apply;
pub mod payload;
pub mod produce;
pub mod query;
pub mod schema;

pub(crate) mod bookkeeping;
pub(crate) mod evaluate;
pub(crate) mod gateway;
pub(crate) mod messages;
pub(crate) mod settle;

pub use gateway::{PhoneRuleEntryView, PhoneRulesNotice, PhoneRulesOverview, PhoneRulesPassReport};
pub use payload::{
    PhoneRuleMatchRecord, PhoneRuleSetRecord, PhoneRuleStateEntry, PhoneRuleStateRecord,
    PhoneRulesCapability,
};
pub use produce::{PHONE_RULES_CAPABILITY_VERSION, PHONE_RULES_REPUBLISH_FLOOR_MS, PhoneRuleWrite};
pub use query::PhoneRuleSetView;

/// Core error reason for a send held by a phone rule.
pub const PHONE_RULE_HELD_REASON: &str = "held by phone rule";

#[cfg(test)]
mod reason_tests {
    #[test]
    fn held_reason_is_stable() {
        assert_eq!(super::PHONE_RULE_HELD_REASON, "held by phone rule");
    }
}
