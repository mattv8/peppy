//! Sanitized UniFFI boundary for phone rules. The phone reads and switches the rules that desktop
//! plugins wrote for it, and runs the gateway pass step. It never writes or reads rule sets as an
//! author, so the desktop-side methods are not exported here.

use crate::{MobileBindingsError, NativeClient, parse_id, with_client};
use peppy_client_core::phone_rules::{
    PhoneRuleEntryView, PhoneRulesNotice, PhoneRulesOverview, PhoneRulesPassReport,
};
use peppy_phone_rules::{Action, Condition, Rule, RuleTransport, Trigger, Weekday};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRulesReport {
    pub messages_scanned: u32,
    pub messages_matched: u32,
    pub sends_held: u32,
    pub sends_refused: u32,
    pub records_published: u32,
    pub more: bool,
    pub progressed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRulesOverview {
    pub master_enabled: bool,
    pub entries: Vec<NativePhoneRuleEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRuleEntry {
    pub plugin_id: String,
    pub plugin_name: String,
    pub writer_device_id: String,
    pub logical_revision: u64,
    pub enabled: bool,
    /// `active`, `switched_off`, `invalid` or `over_limit`.
    pub status: String,
    pub rules: Vec<NativePhoneRule>,
    pub organized_7d: u64,
    pub held_7d: u64,
    pub refused_7d: u64,
    pub changed_at_ms: Option<i64>,
    pub unopened_send_power: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRule {
    pub id: String,
    pub trigger: NativePhoneRuleTrigger,
    pub actions: Vec<NativePhoneRuleAction>,
    pub addresses: Vec<String>,
    pub phrases: Vec<String>,
    pub window: Option<NativePhoneRuleWindow>,
    pub transports: Vec<NativePhoneRuleTransport>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRuleWindow {
    pub start_minute: u16,
    pub end_minute: u16,
    pub weekdays: Vec<NativePhoneRuleWeekday>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePhoneRuleTrigger {
    MessageReceived,
    SendDispatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePhoneRuleAction {
    Archive,
    Pin,
    MarkSeen,
    RecordMatch,
    HoldSend,
    RefuseSend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePhoneRuleWeekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePhoneRuleTransport {
    Sms,
    Mms,
    Rcs,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneRulesNotice {
    pub plugin_id: String,
    pub writer_device_id: String,
    pub can_hold: bool,
    pub can_refuse: bool,
}

#[uniffi::export]
impl NativeClient {
    pub fn publish_phone_rules_capability(&self, now_ms: i64) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_phone_rules_capability(now_ms)
        })
    }

    /// True while a phone rule holds or refuses a command that is still unattempted, so a
    /// revoked producer's retirement must run even when no pending send is listed.
    pub fn phone_rules_fence_any(&self, now_ms: i64) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| client.phone_rules_fence_any(now_ms))
    }

    pub fn run_phone_rules(
        &self,
        now_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<NativePhoneRulesReport, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.run_phone_rules(now_ms, utc_offset_minutes)
        })
        .map(report_view)
    }

    pub fn phone_rules_overview(
        &self,
        now_ms: i64,
    ) -> Result<NativePhoneRulesOverview, MobileBindingsError> {
        with_client(&self.client, |client| client.phone_rules_overview(now_ms)).map(overview_view)
    }

    pub fn set_phone_rules_master_enabled(&self, enabled: bool) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_phone_rules_master_enabled(enabled)
        })
    }

    pub fn set_phone_rule_entry_enabled(
        &self,
        plugin_id: String,
        writer_device_id: String,
        enabled: bool,
    ) -> Result<(), MobileBindingsError> {
        let writer_device_id = parse_id(&writer_device_id)?;
        with_client(&self.client, |client| {
            client.set_phone_rule_entry_enabled(&plugin_id, writer_device_id, enabled)
        })
    }

    pub fn mark_phone_rule_entry_opened(
        &self,
        plugin_id: String,
        writer_device_id: String,
    ) -> Result<(), MobileBindingsError> {
        let writer_device_id = parse_id(&writer_device_id)?;
        with_client(&self.client, |client| {
            client.mark_phone_rule_entry_opened(&plugin_id, writer_device_id)
        })
    }

    pub fn take_phone_rules_notices(
        &self,
    ) -> Result<Vec<NativePhoneRulesNotice>, MobileBindingsError> {
        with_client(&self.client, |client| client.take_phone_rules_notices())
            .map(|notices| notices.into_iter().map(notice_view).collect())
    }
}

fn report_view(value: PhoneRulesPassReport) -> NativePhoneRulesReport {
    NativePhoneRulesReport {
        messages_scanned: value.messages_scanned,
        messages_matched: value.messages_matched,
        sends_held: value.sends_held,
        sends_refused: value.sends_refused,
        records_published: value.records_published,
        more: value.more,
        progressed: value.progressed,
    }
}

fn overview_view(value: PhoneRulesOverview) -> NativePhoneRulesOverview {
    NativePhoneRulesOverview {
        master_enabled: value.master_enabled,
        entries: value.entries.into_iter().map(entry_view).collect(),
    }
}

fn entry_view(value: PhoneRuleEntryView) -> NativePhoneRuleEntry {
    NativePhoneRuleEntry {
        plugin_id: value.plugin_id,
        plugin_name: value.plugin_name,
        writer_device_id: value.writer_device_id.to_string(),
        logical_revision: value.logical_revision,
        enabled: value.enabled,
        status: value.status,
        rules: value.rules.into_iter().map(rule_view).collect(),
        organized_7d: value.organized_7d,
        held_7d: value.held_7d,
        refused_7d: value.refused_7d,
        changed_at_ms: value.changed_at_ms,
        unopened_send_power: value.unopened_send_power,
    }
}

fn notice_view(value: PhoneRulesNotice) -> NativePhoneRulesNotice {
    NativePhoneRulesNotice {
        plugin_id: value.plugin_id,
        writer_device_id: value.writer_device_id.to_string(),
        can_hold: value.can_hold,
        can_refuse: value.can_refuse,
    }
}

/// Each rule holds at most one condition of each type, so every condition fills its own field.
fn rule_view(rule: Rule) -> NativePhoneRule {
    let mut view = NativePhoneRule {
        id: rule.id,
        trigger: trigger_view(rule.trigger),
        actions: rule.actions.into_iter().map(action_view).collect(),
        addresses: Vec::new(),
        phrases: Vec::new(),
        window: None,
        transports: Vec::new(),
    };
    for condition in rule.conditions {
        match condition {
            Condition::Address { any_of } => view.addresses = any_of,
            Condition::BodyContains { any_of } => view.phrases = any_of,
            Condition::TimeWindow {
                start_minute,
                end_minute,
                weekdays,
            } => {
                view.window = Some(NativePhoneRuleWindow {
                    start_minute,
                    end_minute,
                    weekdays: weekdays.into_iter().map(weekday_view).collect(),
                })
            }
            Condition::Transport { any_of } => {
                view.transports = any_of.into_iter().map(transport_view).collect()
            }
        }
    }
    view
}

fn trigger_view(value: Trigger) -> NativePhoneRuleTrigger {
    match value {
        Trigger::MessageReceived => NativePhoneRuleTrigger::MessageReceived,
        Trigger::SendDispatch => NativePhoneRuleTrigger::SendDispatch,
    }
}

fn action_view(value: Action) -> NativePhoneRuleAction {
    match value {
        Action::Archive => NativePhoneRuleAction::Archive,
        Action::Pin => NativePhoneRuleAction::Pin,
        Action::MarkSeen => NativePhoneRuleAction::MarkSeen,
        Action::RecordMatch => NativePhoneRuleAction::RecordMatch,
        Action::HoldSend => NativePhoneRuleAction::HoldSend,
        Action::RefuseSend => NativePhoneRuleAction::RefuseSend,
    }
}

fn weekday_view(value: Weekday) -> NativePhoneRuleWeekday {
    match value {
        Weekday::Mon => NativePhoneRuleWeekday::Mon,
        Weekday::Tue => NativePhoneRuleWeekday::Tue,
        Weekday::Wed => NativePhoneRuleWeekday::Wed,
        Weekday::Thu => NativePhoneRuleWeekday::Thu,
        Weekday::Fri => NativePhoneRuleWeekday::Fri,
        Weekday::Sat => NativePhoneRuleWeekday::Sat,
        Weekday::Sun => NativePhoneRuleWeekday::Sun,
    }
}

fn transport_view(value: RuleTransport) -> NativePhoneRuleTransport {
    match value {
        RuleTransport::Sms => NativePhoneRuleTransport::Sms,
        RuleTransport::Mms => NativePhoneRuleTransport::Mms,
        RuleTransport::Rcs => NativePhoneRuleTransport::Rcs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeOpenConfig, open_native_client};
    use peppy_client_core::DeviceId;
    use peppy_phone_rules::RuleSet;
    use std::sync::Arc;

    const REFUSE_SET: &str = r#"{"rules":[{"id":"refuse-mms","trigger":"sendDispatch",
        "conditions":[{"type":"timeWindow","startMinute":0,"endMinute":1439,"weekdays":[]},
        {"type":"transport","anyOf":["mms"]}],"actions":["refuseSend"]}]}"#;

    fn phone_client() -> (Arc<NativeClient>, DeviceId) {
        let path = std::env::temp_dir().join(format!("phone-rules-{}.db", uuid::Uuid::new_v4()));
        let vault_id = uuid::Uuid::new_v4().to_string();
        let device_id = DeviceId::new();
        let material =
            crate::create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: device_id.to_string(),
            database_key: vec![12; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();
        (client, device_id)
    }

    #[test]
    fn phone_rules_round_trip_through_the_binding() {
        let (client, device_id) = phone_client();
        let now_ms = 1_700_000_000_000;
        assert!(client.publish_phone_rules_capability(now_ms).unwrap());
        assert!(!client.publish_phone_rules_capability(now_ms).unwrap());

        let set: RuleSet = serde_json::from_str(REFUSE_SET).unwrap();
        with_client(&client.client, |core| {
            core.set_phone_rule_set(device_id, "plugin.one", "Plugin One", &set, now_ms)
        })
        .unwrap();

        let overview = client.phone_rules_overview(now_ms).unwrap();
        assert!(overview.master_enabled);
        assert_eq!(overview.entries.len(), 1);
        let entry = &overview.entries[0];
        assert_eq!(entry.plugin_id, "plugin.one");
        assert_eq!(entry.writer_device_id, device_id.to_string());
        assert_eq!(entry.status, "active");
        assert_eq!(entry.rules[0].trigger, NativePhoneRuleTrigger::SendDispatch);
        assert_eq!(
            entry.rules[0].actions,
            vec![NativePhoneRuleAction::RefuseSend]
        );
        assert_eq!(
            entry.rules[0].transports,
            vec![NativePhoneRuleTransport::Mms]
        );
        assert!(entry.rules[0].addresses.is_empty());
        assert_eq!(
            entry.rules[0].window,
            Some(NativePhoneRuleWindow {
                start_minute: 0,
                end_minute: 1439,
                weekdays: Vec::new(),
            })
        );

        let notices = client.take_phone_rules_notices().unwrap();
        assert_eq!(
            notices,
            vec![NativePhoneRulesNotice {
                plugin_id: "plugin.one".into(),
                writer_device_id: device_id.to_string(),
                can_hold: false,
                can_refuse: true,
            }]
        );
        assert!(client.take_phone_rules_notices().unwrap().is_empty());

        client.set_phone_rules_master_enabled(false).unwrap();
        assert!(!client.phone_rules_overview(now_ms).unwrap().master_enabled);
        assert_eq!(
            client.phone_rules_overview(now_ms).unwrap().entries[0].status,
            "switched_off"
        );
        client.set_phone_rules_master_enabled(true).unwrap();

        client
            .set_phone_rule_entry_enabled("plugin.one".into(), device_id.to_string(), false)
            .unwrap();
        assert!(!client.phone_rules_overview(now_ms).unwrap().entries[0].enabled);
        client
            .mark_phone_rule_entry_opened("plugin.one".into(), device_id.to_string())
            .unwrap();
        assert!(!client.phone_rules_overview(now_ms).unwrap().entries[0].unopened_send_power);

        let report = client.run_phone_rules(now_ms, 0).unwrap();
        assert!(!report.more);
    }

    #[test]
    fn phone_rules_reject_a_bad_device_id() {
        let (client, _) = phone_client();
        assert!(matches!(
            client.set_phone_rule_entry_enabled("plugin.one".into(), "bad".into(), true),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            client.mark_phone_rule_entry_opened("plugin.one".into(), "bad".into()),
            Err(MobileBindingsError::InvalidRequest)
        ));
    }

    #[test]
    fn phone_rules_fence_is_false_when_no_rule_holds_work() {
        let (client, device_id) = phone_client();
        let now_ms = 1_700_000_000_000;
        assert!(client.publish_phone_rules_capability(now_ms).unwrap());
        assert!(!client.phone_rules_fence_any(now_ms).unwrap());

        let set: RuleSet = serde_json::from_str(REFUSE_SET).unwrap();
        with_client(&client.client, |core| {
            core.set_phone_rule_set(device_id, "plugin.one", "Plugin One", &set, now_ms)
        })
        .unwrap();
        assert!(!client.phone_rules_fence_any(now_ms).unwrap());
    }

    #[test]
    fn desktop_side_phone_rule_methods_are_not_exported() {
        let kotlin = include_str!(
            "../../../apps/android/app/src/main/java/uniffi/peppy_mobile_bindings/peppy_mobile_bindings.kt"
        );
        for name in [
            "setPhoneRuleSet",
            "withdrawPhoneRuleSet",
            "withdrawPhoneRuleSets",
            "phoneRuleSet",
            "phoneRuleMatches",
            "phoneRuleGateways",
        ] {
            assert!(!kotlin.contains(name), "{name} must not be exported");
        }
    }
}
