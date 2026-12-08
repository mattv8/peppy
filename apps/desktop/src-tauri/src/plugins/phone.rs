//! Phone rules for the plugin host. The broker reads and writes them through `PhoneRulesPort`,
//! which the session implements and tests replace. This module also holds the pure decisions:
//! the match cursor, the write budget, the grant check for a rule set, and which stored sets a
//! plugin may keep after a grant change.
use super::dto::host_error;
use super::permissions::Grants;
use crate::session::Session;
use peppy_client_core::phone_rules::PhoneRuleWrite;
use peppy_client_core::{DeviceId, Error as CoreError};
use peppy_phone_rules::RuleSet;
use peppy_plugin_api::{
    phone_rules_required_permissions, HostError, HostErrorCode, Permission, PhoneMatch,
    PhoneRulesGetResult, PhoneRulesStatus,
};
use std::collections::{HashMap, VecDeque};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Writes (set or clear) one plugin may attempt per window.
pub const WRITE_BUDGET: usize = 10;
pub const WRITE_WINDOW: Duration = Duration::from_secs(60);

/// A gateway this desktop holds a capability for. `label` is the device's name when known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gateway {
    pub id: String,
    pub label: Option<String>,
}

/// This desktop's rule set for one plugin on one gateway. `rules` is `None` when withdrawn, and
/// also when the stored rules are not usable here (a newer vocabulary), which is not a withdrawal.
#[derive(Debug, PartialEq, Eq)]
pub struct StoredRules {
    pub rules: Option<RuleSet>,
    pub withdrawn: bool,
    pub status: Option<String>,
    pub phone_enabled: Option<bool>,
}

/// One match record with the id its paging cursor needs.
#[derive(Debug, PartialEq, Eq)]
pub struct MatchRow {
    pub match_id: Uuid,
    pub record: PhoneMatch,
}

/// The position after which the next match page starts: the last record's time and id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchCursor {
    pub at_ms: i64,
    pub match_id: Uuid,
}

/// Everything the phone host methods and the lifecycle need from the vault.
pub trait PhoneRulesPort: Send + Sync {
    fn gateways(&self) -> Result<Vec<Gateway>, HostError>;
    fn stored(&self, gateway: &str, plugin_id: &str) -> Result<Option<StoredRules>, HostError>;
    /// `true` when a new revision was written, `false` for an unchanged set.
    fn write(
        &self,
        gateway: &str,
        plugin_id: &str,
        plugin_name: &str,
        rules: &RuleSet,
    ) -> Result<bool, HostError>;
    fn withdraw(&self, gateway: &str, plugin_id: &str) -> Result<bool, HostError>;
    fn withdraw_everywhere(&self, plugin_id: &str) -> Result<u32, HostError>;
    /// The `(gateway, plugin id)` of every live set this desktop wrote.
    fn written(&self) -> Result<Vec<(String, String)>, HostError>;
    fn matches(
        &self,
        gateway: &str,
        plugin_id: &str,
        before: Option<&MatchCursor>,
        limit: u32,
    ) -> Result<Vec<MatchRow>, HostError>;
}

/// The port of a broker that has no vault behind it. Every call is `unavailable`.
pub struct NoPhoneRules;

impl PhoneRulesPort for NoPhoneRules {
    fn gateways(&self) -> Result<Vec<Gateway>, HostError> {
        Err(unavailable())
    }

    fn written(&self) -> Result<Vec<(String, String)>, HostError> {
        Err(unavailable())
    }

    fn stored(&self, _: &str, _: &str) -> Result<Option<StoredRules>, HostError> {
        Err(unavailable())
    }

    fn write(&self, _: &str, _: &str, _: &str, _: &RuleSet) -> Result<bool, HostError> {
        Err(unavailable())
    }

    fn withdraw(&self, _: &str, _: &str) -> Result<bool, HostError> {
        Err(unavailable())
    }

    fn withdraw_everywhere(&self, _: &str) -> Result<u32, HostError> {
        Err(unavailable())
    }

    fn matches(
        &self,
        _: &str,
        _: &str,
        _: Option<&MatchCursor>,
        _: u32,
    ) -> Result<Vec<MatchRow>, HostError> {
        Err(unavailable())
    }
}

/// The port backed by the live session's client.
pub struct SessionPhoneRules {
    session: Arc<Session>,
}

impl SessionPhoneRules {
    pub fn new(session: Arc<Session>) -> Self {
        Self { session }
    }
}

impl PhoneRulesPort for SessionPhoneRules {
    fn gateways(&self) -> Result<Vec<Gateway>, HostError> {
        let names = self.session.phone_rule_gateway_names();
        let ids = self.session.phone_rule_gateways().map_err(core_error)?;
        Ok(ids
            .into_iter()
            .map(|id| {
                let id = id.to_string();
                let label = names.get(&id).filter(|name| !name.is_empty()).cloned();
                Gateway { id, label }
            })
            .collect())
    }

    fn stored(&self, gateway: &str, plugin_id: &str) -> Result<Option<StoredRules>, HostError> {
        let view = self
            .session
            .phone_rule_set(parse_gateway(gateway)?, plugin_id)
            .map_err(core_error)?;
        Ok(view.map(|view| StoredRules {
            rules: view.rule_set,
            withdrawn: view.withdrawn,
            status: view.status,
            phone_enabled: view.master_enabled,
        }))
    }

    fn write(
        &self,
        gateway: &str,
        plugin_id: &str,
        plugin_name: &str,
        rules: &RuleSet,
    ) -> Result<bool, HostError> {
        let written = self
            .session
            .set_phone_rule_set(
                parse_gateway(gateway)?,
                plugin_id,
                plugin_name,
                rules,
                now_ms(),
            )
            .map_err(core_error)?;
        Ok(matches!(written, PhoneRuleWrite::Written { .. }))
    }

    fn withdraw(&self, gateway: &str, plugin_id: &str) -> Result<bool, HostError> {
        self.session
            .withdraw_phone_rule_set(parse_gateway(gateway)?, plugin_id, now_ms())
            .map_err(core_error)
    }

    fn withdraw_everywhere(&self, plugin_id: &str) -> Result<u32, HostError> {
        self.session
            .withdraw_phone_rule_sets(plugin_id, now_ms())
            .map_err(core_error)
    }

    fn written(&self) -> Result<Vec<(String, String)>, HostError> {
        Ok(self
            .session
            .phone_rule_sets_written()
            .map_err(core_error)?
            .into_iter()
            .map(|(gateway, plugin_id)| (gateway.to_string(), plugin_id))
            .collect())
    }

    fn matches(
        &self,
        gateway: &str,
        plugin_id: &str,
        before: Option<&MatchCursor>,
        limit: u32,
    ) -> Result<Vec<MatchRow>, HostError> {
        let before = before.map(|cursor| (cursor.at_ms, cursor.match_id));
        let records = self
            .session
            .phone_rule_matches(parse_gateway(gateway)?, plugin_id, before, limit)
            .map_err(core_error)?;
        Ok(records
            .into_iter()
            .map(|record| MatchRow {
                match_id: record.match_id,
                record: PhoneMatch {
                    rule_id: record.rule_id,
                    trigger: record.trigger,
                    outcomes: record.outcomes,
                    at_ms: record.at_ms,
                    message_id: record.message_id.map(|id| id.to_string()),
                    command_id: record.command_id.map(|id| id.to_string()),
                },
            })
            .collect())
    }
}

fn parse_gateway(gateway: &str) -> Result<DeviceId, HostError> {
    DeviceId::from_str(gateway).map_err(|_| not_found())
}

/// Maps a core refusal to a host code. The core reports a gateway without rule support as an
/// invalid request with a fixed reason.
fn core_error(error: CoreError) -> HostError {
    match error {
        CoreError::InvalidRequest("phone rules unsupported") => not_found(),
        CoreError::InvalidRequest(_) => host_error(
            HostErrorCode::InvalidArgs,
            "The phone rules request is invalid.",
        ),
        CoreError::KeysUnavailable => {
            host_error(HostErrorCode::Unavailable, "The vault is locked.")
        }
        _ => unavailable(),
    }
}

fn not_found() -> HostError {
    host_error(HostErrorCode::NotFound, "That phone is not available.")
}

fn unavailable() -> HostError {
    host_error(HostErrorCode::Unavailable, "Phone rules are unavailable.")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// The host's answer for `phone.rules.get`: rules and status only while the stored set is live.
pub fn rules_result(stored: Option<StoredRules>) -> PhoneRulesGetResult {
    match stored {
        Some(StoredRules {
            rules: Some(rules),
            status,
            phone_enabled,
            ..
        }) => PhoneRulesGetResult {
            rules: Some(rules.rules),
            status: Some(status_of(status.as_deref())),
            phone_enabled,
        },
        _ => PhoneRulesGetResult {
            rules: None,
            status: None,
            phone_enabled: None,
        },
    }
}

/// A status the phone reported. No report yet, or an unknown value, is `pending`.
fn status_of(reported: Option<&str>) -> PhoneRulesStatus {
    match reported {
        Some("active") => PhoneRulesStatus::Active,
        Some("switched_off") => PhoneRulesStatus::SwitchedOff,
        Some("invalid") => PhoneRulesStatus::Invalid,
        Some("over_limit") => PhoneRulesStatus::OverLimit,
        _ => PhoneRulesStatus::Pending,
    }
}

impl MatchCursor {
    /// `<at_ms>.<match id>`, the opaque form the plugin passes back.
    pub fn encode(&self) -> String {
        format!("{}.{}", self.at_ms, self.match_id)
    }

    pub fn decode(raw: &str) -> Result<Self, HostError> {
        let invalid = || host_error(HostErrorCode::InvalidArgs, "The match cursor is invalid.");
        let (at_ms, match_id) = raw.split_once('.').ok_or_else(invalid)?;
        Ok(Self {
            at_ms: at_ms.parse().map_err(|_| invalid())?,
            match_id: Uuid::parse_str(match_id).map_err(|_| invalid())?,
        })
    }
}

/// Writes one plugin may attempt in a rolling window. Refused attempts are not counted.
#[derive(Default, Debug)]
pub struct WriteBudget {
    spent: VecDeque<Instant>,
}

impl WriteBudget {
    /// Takes one write from the budget at `now`. `false` when the window is full.
    pub fn spend(&mut self, now: Instant) -> bool {
        while self
            .spent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= WRITE_WINDOW)
        {
            self.spent.pop_front();
        }
        if self.spent.len() >= WRITE_BUDGET {
            return false;
        }
        self.spent.push_back(now);
        true
    }
}

/// `permission_denied` for the first of `needed` that the plugin does not hold, named in the text.
pub fn require_permissions(granted: &Grants, needed: &[Permission]) -> Result<(), HostError> {
    match needed
        .iter()
        .find(|permission| !granted.contains(permission))
    {
        None => Ok(()),
        Some(missing) => Err(host_error(
            HostErrorCode::PermissionDenied,
            &format!(
                "This rule set needs the {} permission.",
                permission_name(missing)
            ),
        )),
    }
}

fn permission_name(permission: &Permission) -> String {
    serde_json::to_value(permission)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// One write gate per plugin id. A phone write and a settlement for the same plugin take it in
/// turn, so a write that passed its lease check finishes before a settlement reads the vault. The
/// host owns the gates and every broker it builds shares them, so a rebuilt broker cannot open a
/// second gate for the same plugin.
///
/// Consequence: a lifecycle action, and anything else waiting for the host lock, waits for an
/// admitted rule write of that plugin to finish. The wait is bounded by the core's own lock holds.
/// The map holds one entry per plugin id seen in this process and is never pruned.
/// A test check run inside a gate, with the gate's mutex.
#[cfg(test)]
type InsideCheck = Box<dyn Fn(&Mutex<()>) + Send>;

#[derive(Default)]
pub struct PhoneWriteGates {
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Test seam: each caller that is about to take a gate is reported here, before it waits.
    #[cfg(test)]
    arrivals_probe: Mutex<Option<std::sync::mpsc::Sender<String>>>,
    #[cfg(test)]
    arrivals: Mutex<Vec<String>>,
    /// Test seam: runs inside the gate with the plugin's gate mutex, once it is taken.
    #[cfg(test)]
    inside: Mutex<Option<InsideCheck>>,
}

impl PhoneWriteGates {
    /// Waits for writes that could have passed a lease check before retirement. The caller
    /// cancels the relevant leases first, so acquiring a gate after this snapshot cannot admit
    /// another write on a retired lease. Never hold the map lock while waiting on a gate.
    pub(super) fn drain(&self) {
        let plugin_ids: Vec<_> = self
            .gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        for plugin_id in plugin_ids {
            self.serialize(&plugin_id, || ());
        }
    }

    /// Runs `op` while the plugin's gate is held. `op` must not wait for the host lock or for a
    /// plugin's turn, or a lifecycle action and a plugin call could wait on each other.
    pub fn serialize<T>(&self, plugin_id: &str, op: impl FnOnce() -> T) -> T {
        let gate = self.gate_of(plugin_id);
        #[cfg(test)]
        self.note_arrival(plugin_id);
        let _held = gate.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.run_inside(&gate);
        op()
    }

    #[cfg(test)]
    fn run_inside(&self, gate: &Mutex<()>) {
        if let Some(check) = self
            .inside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            check(gate);
        }
    }

    /// Test seam: a check run inside every gate, while the gate's mutex is held.
    #[cfg(test)]
    pub fn watch_inside(&self, check: impl Fn(&Mutex<()>) + Send + 'static) {
        *self.inside.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(check));
    }

    fn gate_of(&self, plugin_id: &str) -> Arc<Mutex<()>> {
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(gates.entry(plugin_id.to_owned()).or_default())
    }

    #[cfg(test)]
    fn note_arrival(&self, plugin_id: &str) {
        self.arrivals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(plugin_id.to_owned());
        if let Some(probe) = self
            .arrivals_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            let _ = probe.send(plugin_id.to_owned());
        }
    }

    /// Test seam: reports each caller that arrives at a gate, before it waits for it.
    #[cfg(test)]
    pub fn watch_arrivals(&self, probe: std::sync::mpsc::Sender<String>) {
        *self
            .arrivals_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(probe);
    }

    /// Test seam: the plugin's gate, to hold it from a test.
    #[cfg(test)]
    pub fn gate_for_test(&self, plugin_id: &str) -> Arc<Mutex<()>> {
        self.gate_of(plugin_id)
    }

    /// Test seam: how many callers have arrived at `plugin_id`'s gate.
    #[cfg(test)]
    pub fn arrivals_for(&self, plugin_id: &str) -> usize {
        self.arrivals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|id| id.as_str() == plugin_id)
            .count()
    }
}

/// Whether a live set of a plugin may stay on the phone, judged from the plugin's current, authorized
/// state alone. A gateway this desktop no longer holds keeps nothing, and neither does a plugin whose
/// grant is missing (`granted` is `None`) or lacks `phone:rules`. A set this desktop can decode stays
/// while the grant covers the permissions it needs. A set it cannot decode has no checkable needs, so
/// it stays only while the grant holds all three phone permissions: then no rule set could need one
/// the grant lacks.
pub fn keeps_set(
    gateway_known: bool,
    stored: Option<&StoredRules>,
    granted: Option<&Grants>,
) -> bool {
    if !gateway_known {
        return false;
    }
    let Some(granted) = granted.filter(|grants| grants.contains(&Permission::PhoneRules)) else {
        return false;
    };
    let Some(stored) = stored else {
        return true;
    };
    if stored.withdrawn {
        return true;
    }
    match &stored.rules {
        Some(rules) => phone_rules_required_permissions(rules)
            .iter()
            .all(|permission| granted.contains(permission)),
        None => [
            Permission::PhoneRules,
            Permission::PhoneSends,
            Permission::MessagesReadAll,
        ]
        .iter()
        .all(|permission| granted.contains(permission)),
    }
}

/// Withdraws every live set of `plugin_id` that the plugin may no longer keep, under `granted` (see
/// `keeps_set`). `granted` is `None` when the plugin is not installed or not approved: then every set
/// goes.
pub fn settle(
    port: &dyn PhoneRulesPort,
    plugin_id: &str,
    granted: Option<&Grants>,
) -> Result<(), HostError> {
    let Some(granted) = granted.filter(|grants| grants.contains(&Permission::PhoneRules)) else {
        port.withdraw_everywhere(plugin_id)?;
        return Ok(());
    };
    let gateways = port.gateways()?;
    for (gateway, _) in port
        .written()?
        .into_iter()
        .filter(|(_, written_for)| written_for == plugin_id)
    {
        let known = gateways.iter().any(|known| known.id == gateway);
        let stored = port.stored(&gateway, plugin_id)?;
        if !keeps_set(known, stored.as_ref(), Some(granted)) {
            port.withdraw(&gateway, plugin_id)?;
        }
    }
    Ok(())
}

/// One phone that holds a live rule set this desktop wrote for a plugin, and the status of that
/// set on the phone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneRuleEntry {
    pub gateway_id: String,
    pub label: Option<String>,
    pub status: PhoneEntryStatus,
}

/// The status the settings view shows for one phone's rule set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PhoneEntryStatus {
    Running,
    Off,
    Invalid,
    Pending,
}

/// The status of one phone's set. The phone's `invalid` report comes first. Then come a set the
/// phone switched off, and a phone whose master switch is off. Then `active`. No report, or an
/// unknown one, is `pending`.
fn entry_status(stored: &StoredRules) -> PhoneEntryStatus {
    match stored.status.as_deref() {
        Some("invalid") => PhoneEntryStatus::Invalid,
        Some("switched_off" | "over_limit") => PhoneEntryStatus::Off,
        _ if stored.phone_enabled == Some(false) => PhoneEntryStatus::Off,
        Some("active") => PhoneEntryStatus::Running,
        _ => PhoneEntryStatus::Pending,
    }
}

/// The phones holding this desktop's rule sets for one plugin, for the settings view.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPhoneRules {
    pub plugin_id: String,
    pub phones: Vec<PhoneRuleEntry>,
}

/// The phones that hold a live rule set this desktop wrote for `plugin_id`.
pub fn phones_of(
    port: &dyn PhoneRulesPort,
    gateways: &[Gateway],
    plugin_id: &str,
) -> Result<Vec<PhoneRuleEntry>, HostError> {
    let mut phones = Vec::new();
    for gateway in gateways {
        let Some(stored) = port.stored(&gateway.id, plugin_id)? else {
            continue;
        };
        if stored.withdrawn {
            continue;
        }
        phones.push(PhoneRuleEntry {
            status: entry_status(&stored),
            gateway_id: gateway.id.clone(),
            label: gateway.label.clone(),
        });
    }
    Ok(phones)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_phone_rules::{Action, Condition, Rule, Trigger};
    use std::sync::Mutex;

    fn record_set(rules: Vec<Rule>) -> RuleSet {
        RuleSet { rules }
    }

    fn archive_rule() -> Rule {
        Rule {
            id: "archive-promo".into(),
            trigger: Trigger::MessageReceived,
            conditions: vec![Condition::BodyContains {
                any_of: vec!["promo".into()],
            }],
            actions: vec![Action::Archive],
        }
    }

    fn hold_rule() -> Rule {
        Rule {
            id: "hold-night".into(),
            trigger: Trigger::SendDispatch,
            conditions: vec![Condition::TimeWindow {
                start_minute: 60,
                end_minute: 120,
                weekdays: Vec::new(),
            }],
            actions: vec![Action::HoldSend],
        }
    }

    /// A port that remembers calls, for the settlement tests.
    struct Recording {
        gateways: Vec<Gateway>,
        stored: Vec<(String, RuleSet)>,
        withdrawn: Mutex<Vec<String>>,
        everywhere: Mutex<u32>,
        fail: bool,
    }

    impl PhoneRulesPort for Recording {
        fn gateways(&self) -> Result<Vec<Gateway>, HostError> {
            if self.fail {
                return Err(unavailable());
            }
            Ok(self.gateways.clone())
        }
        fn stored(&self, gateway: &str, _: &str) -> Result<Option<StoredRules>, HostError> {
            Ok(self
                .stored
                .iter()
                .find(|(id, _)| id == gateway)
                .map(|(_, rules)| StoredRules {
                    rules: Some(rules.clone()),
                    withdrawn: false,
                    status: None,
                    phone_enabled: None,
                }))
        }
        fn write(&self, _: &str, _: &str, _: &str, _: &RuleSet) -> Result<bool, HostError> {
            Ok(true)
        }
        fn withdraw(&self, gateway: &str, _: &str) -> Result<bool, HostError> {
            self.withdrawn.lock().unwrap().push(gateway.to_owned());
            Ok(true)
        }
        fn withdraw_everywhere(&self, _: &str) -> Result<u32, HostError> {
            if self.fail {
                return Err(unavailable());
            }
            *self.everywhere.lock().unwrap() += 1;
            Ok(0)
        }
        fn matches(
            &self,
            _: &str,
            _: &str,
            _: Option<&MatchCursor>,
            _: u32,
        ) -> Result<Vec<MatchRow>, HostError> {
            Ok(Vec::new())
        }
        fn written(&self) -> Result<Vec<(String, String)>, HostError> {
            if self.fail {
                return Err(unavailable());
            }
            Ok(self
                .stored
                .iter()
                .map(|(gateway, _)| (gateway.clone(), "com.example.notes".to_owned()))
                .collect())
        }
    }

    fn gateway(id: &str) -> Gateway {
        Gateway {
            id: id.into(),
            label: None,
        }
    }

    fn recording(stored: Vec<(&str, RuleSet)>) -> Recording {
        Recording {
            gateways: vec![gateway("gw-a"), gateway("gw-b")],
            stored: stored
                .into_iter()
                .map(|(id, rules)| (id.to_owned(), rules))
                .collect(),
            withdrawn: Mutex::new(Vec::new()),
            everywhere: Mutex::new(0),
            fail: false,
        }
    }

    #[test]
    fn budget_allows_ten_writes_then_refuses_until_the_window_slides() {
        let start = Instant::now();
        let mut budget = WriteBudget::default();
        for second in 0..10 {
            assert!(budget.spend(start + Duration::from_secs(second)));
        }
        assert!(!budget.spend(start + Duration::from_secs(10)));
        assert!(!budget.spend(start + Duration::from_secs(59)));
        // The first write leaves the window at 60 seconds, so one more fits.
        assert!(budget.spend(start + Duration::from_secs(60)));
        assert!(!budget.spend(start + Duration::from_secs(60)));
        assert!(budget.spend(start + Duration::from_secs(70)));
    }

    #[test]
    fn statuses_map_and_unknown_ones_are_pending() {
        assert_eq!(status_of(Some("active")), PhoneRulesStatus::Active);
        assert_eq!(
            status_of(Some("switched_off")),
            PhoneRulesStatus::SwitchedOff
        );
        assert_eq!(status_of(Some("invalid")), PhoneRulesStatus::Invalid);
        assert_eq!(status_of(Some("over_limit")), PhoneRulesStatus::OverLimit);
        assert_eq!(
            status_of(Some("from_the_future")),
            PhoneRulesStatus::Pending
        );
        assert_eq!(status_of(None), PhoneRulesStatus::Pending);
    }

    #[test]
    fn a_withdrawn_or_missing_set_reports_no_rules_and_no_status() {
        let missing = rules_result(None);
        assert_eq!(missing.rules, None);
        assert_eq!(missing.status, None);
        let withdrawn = rules_result(Some(StoredRules {
            rules: None,
            withdrawn: true,
            status: Some("active".into()),
            phone_enabled: Some(true),
        }));
        assert_eq!(withdrawn.rules, None);
        assert_eq!(withdrawn.status, None);
        let live = rules_result(Some(StoredRules {
            rules: Some(record_set(vec![archive_rule()])),
            withdrawn: false,
            status: None,
            phone_enabled: Some(true),
        }));
        assert_eq!(live.rules.unwrap().len(), 1);
        assert_eq!(live.status, Some(PhoneRulesStatus::Pending));
    }

    #[test]
    fn match_cursor_round_trips_and_refuses_malformed_input() {
        let cursor = MatchCursor {
            at_ms: 1_767_517_200_000,
            match_id: Uuid::from_u128(7),
        };
        assert_eq!(MatchCursor::decode(&cursor.encode()).unwrap(), cursor);
        for raw in ["", "12", "x.00000000-0000-0000-0000-000000000007", "1.nope"] {
            assert_eq!(
                MatchCursor::decode(raw).unwrap_err().code,
                HostErrorCode::InvalidArgs,
                "{raw}"
            );
        }
    }

    #[test]
    fn a_grant_missing_a_needed_permission_is_named() {
        let granted = vec![Permission::PhoneRules];
        let error = require_permissions(&granted, &[Permission::PhoneSends]).unwrap_err();
        assert_eq!(error.code, HostErrorCode::PermissionDenied);
        assert!(error.message.contains("phone:sends"));
        assert!(require_permissions(&granted, &[]).is_ok());
    }

    #[test]
    fn settle_without_phone_rules_withdraws_every_set() {
        let port = recording(vec![("gw-a", record_set(vec![archive_rule()]))]);
        settle(&port, "com.example.notes", None).unwrap();
        settle(&port, "com.example.notes", Some(&vec![Permission::Storage])).unwrap();
        assert_eq!(*port.everywhere.lock().unwrap(), 2);
        assert!(port.withdrawn.lock().unwrap().is_empty());
    }

    #[test]
    fn settle_withdraws_only_the_sets_whose_permission_is_gone() {
        let window_archive = Rule {
            id: "archive-night".into(),
            trigger: Trigger::MessageReceived,
            conditions: vec![Condition::TimeWindow {
                start_minute: 60,
                end_minute: 120,
                weekdays: Vec::new(),
            }],
            actions: vec![Action::Archive],
        };
        let port = recording(vec![
            ("gw-a", record_set(vec![hold_rule()])),
            ("gw-b", record_set(vec![window_archive])),
        ]);
        let without_sends = vec![Permission::PhoneRules];
        settle(&port, "com.example.notes", Some(&without_sends)).unwrap();
        assert_eq!(*port.withdrawn.lock().unwrap(), vec!["gw-a".to_owned()]);
        assert_eq!(*port.everywhere.lock().unwrap(), 0);
    }

    #[test]
    fn settle_keeps_a_set_whose_permissions_are_all_granted() {
        let port = recording(vec![("gw-a", record_set(vec![hold_rule()]))]);
        let granted = vec![Permission::PhoneRules, Permission::PhoneSends];
        settle(&port, "com.example.notes", Some(&granted)).unwrap();
        assert!(port.withdrawn.lock().unwrap().is_empty());
    }

    #[test]
    fn settle_reports_a_failed_port_so_the_caller_can_retry() {
        let mut port = recording(Vec::new());
        port.fail = true;
        assert!(settle(&port, "com.example.notes", None).is_err());
    }

    #[test]
    fn settle_withdraws_a_set_on_a_gateway_this_desktop_no_longer_holds() {
        let port = recording(vec![("gw-c", record_set(vec![hold_rule()]))]);
        let granted = vec![Permission::PhoneRules, Permission::PhoneSends];
        settle(&port, "com.example.notes", Some(&granted)).unwrap();
        assert_eq!(*port.withdrawn.lock().unwrap(), vec!["gw-c".to_owned()]);
    }

    #[test]
    fn entry_status_follows_the_phones_report_and_its_master_switch() {
        let set = |status: Option<&str>, phone_enabled| StoredRules {
            rules: Some(record_set(vec![archive_rule()])),
            withdrawn: false,
            status: status.map(str::to_owned),
            phone_enabled,
        };
        let cases = [
            (set(Some("invalid"), Some(true)), PhoneEntryStatus::Invalid),
            (set(Some("invalid"), Some(false)), PhoneEntryStatus::Invalid),
            (set(Some("switched_off"), Some(true)), PhoneEntryStatus::Off),
            (set(Some("over_limit"), Some(true)), PhoneEntryStatus::Off),
            (set(None, Some(false)), PhoneEntryStatus::Off),
            (set(Some("active"), Some(false)), PhoneEntryStatus::Off),
            (set(Some("active"), Some(true)), PhoneEntryStatus::Running),
            (set(None, Some(true)), PhoneEntryStatus::Pending),
            (
                set(Some("from_the_future"), None),
                PhoneEntryStatus::Pending,
            ),
        ];
        for (stored, expected) in cases {
            assert_eq!(entry_status(&stored), expected, "{stored:?}");
        }
    }

    #[test]
    fn a_phone_entry_serializes_its_gateway_label_and_status() {
        let entry = PhoneRuleEntry {
            gateway_id: "gw-a".into(),
            label: None,
            status: PhoneEntryStatus::Running,
        };
        assert_eq!(
            serde_json::to_value(entry).unwrap(),
            serde_json::json!({ "gatewayId": "gw-a", "label": null, "status": "running" })
        );
    }

    #[test]
    fn plugin_phone_rules_serializes_each_status_under_its_plugin_id() {
        let statuses = [
            (PhoneEntryStatus::Running, "running"),
            (PhoneEntryStatus::Off, "off"),
            (PhoneEntryStatus::Invalid, "invalid"),
            (PhoneEntryStatus::Pending, "pending"),
        ];
        for (status, text) in statuses {
            let value = serde_json::to_value(PluginPhoneRules {
                plugin_id: "com.example.notes".into(),
                phones: vec![PhoneRuleEntry {
                    gateway_id: "gw-a".into(),
                    label: Some("Pixel 8".into()),
                    status,
                }],
            })
            .unwrap();
            assert_eq!(
                value,
                serde_json::json!({
                    "pluginId": "com.example.notes",
                    "phones": [{ "gatewayId": "gw-a", "label": "Pixel 8", "status": text }]
                })
            );
        }
    }

    /// A vault with one gateway and at most one stored set, for the projection tests.
    struct OneSet(Option<StoredRules>);

    impl PhoneRulesPort for OneSet {
        fn gateways(&self) -> Result<Vec<Gateway>, HostError> {
            Ok(vec![gateway("gw-a")])
        }

        fn stored(&self, _: &str, _: &str) -> Result<Option<StoredRules>, HostError> {
            Ok(self.0.as_ref().map(|stored| StoredRules {
                rules: stored.rules.clone(),
                withdrawn: stored.withdrawn,
                status: stored.status.clone(),
                phone_enabled: stored.phone_enabled,
            }))
        }

        fn write(&self, _: &str, _: &str, _: &str, _: &RuleSet) -> Result<bool, HostError> {
            Err(unavailable())
        }

        fn withdraw(&self, _: &str, _: &str) -> Result<bool, HostError> {
            Err(unavailable())
        }

        fn withdraw_everywhere(&self, _: &str) -> Result<u32, HostError> {
            Err(unavailable())
        }

        fn written(&self) -> Result<Vec<(String, String)>, HostError> {
            Ok(self
                .0
                .iter()
                .map(|_| ("gw-a".to_owned(), "com.example.notes".to_owned()))
                .collect())
        }

        fn matches(
            &self,
            _: &str,
            _: &str,
            _: Option<&MatchCursor>,
            _: u32,
        ) -> Result<Vec<MatchRow>, HostError> {
            Err(unavailable())
        }
    }

    #[test]
    fn settings_lists_every_live_set_including_an_inert_one_and_no_withdrawn_one() {
        let inert = StoredRules {
            rules: None,
            withdrawn: false,
            status: Some("invalid".into()),
            phone_enabled: Some(true),
        };
        let listed = phones_of(
            &OneSet(Some(inert)),
            &[gateway("gw-a")],
            "com.example.notes",
        )
        .unwrap();
        assert_eq!(
            listed,
            vec![PhoneRuleEntry {
                gateway_id: "gw-a".into(),
                label: None,
                status: PhoneEntryStatus::Invalid,
            }]
        );
        let withdrawn = StoredRules {
            rules: None,
            withdrawn: true,
            status: Some("active".into()),
            phone_enabled: Some(true),
        };
        assert!(phones_of(
            &OneSet(Some(withdrawn)),
            &[gateway("gw-a")],
            "com.example.notes"
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn a_decodable_set_stays_only_while_the_grant_covers_what_it_needs() {
        let stored = StoredRules {
            rules: Some(record_set(vec![hold_rule()])),
            withdrawn: false,
            status: None,
            phone_enabled: None,
        };
        let with_sends = vec![Permission::PhoneRules, Permission::PhoneSends];
        let without_sends = vec![Permission::PhoneRules];
        assert!(keeps_set(true, Some(&stored), Some(&with_sends)));
        assert!(!keeps_set(true, Some(&stored), Some(&without_sends)));
    }

    #[test]
    fn a_set_this_desktop_cannot_decode_stays_only_with_all_three_phone_permissions() {
        let undecodable = StoredRules {
            rules: None,
            withdrawn: false,
            status: None,
            phone_enabled: None,
        };
        let all_three = vec![
            Permission::PhoneRules,
            Permission::PhoneSends,
            Permission::MessagesReadAll,
        ];
        let without_reads = vec![Permission::PhoneRules, Permission::PhoneSends];
        assert!(keeps_set(true, Some(&undecodable), Some(&all_three)));
        assert!(!keeps_set(true, Some(&undecodable), Some(&without_reads)));
        assert!(!keeps_set(
            true,
            Some(&undecodable),
            Some(&vec![Permission::Storage])
        ));
        assert!(!keeps_set(false, Some(&undecodable), Some(&all_three)));
    }
}
