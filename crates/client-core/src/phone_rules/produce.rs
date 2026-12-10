//! Produce APIs for phone rules. A desktop writes its rule sets for a gateway; the gateway
//! publishes its capability, and later its state and matches. Each write is enqueued as this
//! device's event and applied locally in the same transaction, exactly as the journal would.

use super::apply::{self, Outcome};
use super::payload::{
    PhoneRuleMatchRecord, PhoneRuleSetRecord, PhoneRuleStateRecord, PhoneRulesCapability,
};
use super::query::stored_rule;
use crate::{
    Client, Ctx, DeviceId, EnvelopePurpose, Error, PrivatePayload, enqueue,
    ensure_recovery_complete, get_meta, set_meta, to_i64,
};
use peppy_phone_rules::{RuleSet, validate_rule_set};
use rusqlite::{Connection, TransactionBehavior, params};

pub const PHONE_RULES_CAPABILITY_VERSION: u32 = 1;
pub const PHONE_RULES_REPUBLISH_FLOOR_MS: i64 = 24 * 60 * 60_000;

const CAPABILITY_PUBLISHED_AT: &str = "phone_rules_capability_published_ms";

/// What a rule set write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneRuleWrite {
    Written { logical_revision: u64 },
    Unchanged,
}

fn active_epoch(ctx: &Ctx) -> Result<u32, Error> {
    ctx.active_epoch
        .filter(|epoch| ctx.keys.contains_key(epoch))
        .ok_or(Error::KeysUnavailable)
}

/// Enqueues `payload` as this device's event and applies it locally, as the journal would.
fn publish(conn: &Connection, ctx: &Ctx, payload: &PrivatePayload) -> Result<(), Error> {
    let epoch = active_epoch(ctx)?;
    let (_, sequence) = enqueue(conn, ctx, EnvelopePurpose::Event, None, None, payload)?;
    match apply::record(conn, payload, ctx.device_id, to_i64(sequence)?, epoch)? {
        Outcome::Applied => Ok(()),
        Outcome::Ignored | Outcome::Invalid => Err(Error::InvalidRequest("phone rule record")),
    }
}

/// Enqueues and locally applies this gateway's state record. The caller owns the transaction.
pub(crate) fn enqueue_state(
    conn: &Connection,
    ctx: &Ctx,
    record: &PhoneRuleStateRecord,
) -> Result<(), Error> {
    publish(conn, ctx, &PrivatePayload::PhoneRuleState(record.clone()))
}

/// Enqueues and locally applies this gateway's match record. The caller owns the transaction.
pub(crate) fn enqueue_match(
    conn: &Connection,
    ctx: &Ctx,
    record: &PhoneRuleMatchRecord,
) -> Result<(), Error> {
    publish(conn, ctx, &PrivatePayload::PhoneRuleMatch(record.clone()))
}

/// Whether this device's capability must be enqueued now: none for the active epoch, or the last
/// publication is at least the republish floor old.
fn capability_due(conn: &Connection, ctx: &Ctx, epoch: u32, now_ms: i64) -> Result<bool, Error> {
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_rules_capabilities WHERE device_id=? AND key_epoch=?)",
        params![ctx.device_id.to_string(), epoch],
        |row| row.get(0),
    )?;
    if !published {
        return Ok(true);
    }
    let last = get_meta(conn, CAPABILITY_PUBLISHED_AT)?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(i64::MIN);
    Ok(now_ms.saturating_sub(last) >= PHONE_RULES_REPUBLISH_FLOOR_MS)
}

/// The next logical revision for a key: one past the stored revision, and at least `now_ms`.
fn next_revision(stored: Option<u64>, now_ms: i64) -> Result<u64, Error> {
    let floor = u64::try_from(now_ms).unwrap_or(0);
    let next = stored.unwrap_or(0).saturating_add(1).max(floor);
    if next < i64::MAX as u64 {
        Ok(next)
    } else {
        Err(Error::InvalidRequest("phone rule revision"))
    }
}

fn gateway_has_capability(conn: &Connection, gateway: DeviceId) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_rules_capabilities WHERE device_id=?)",
        [gateway.to_string()],
        |row| row.get(0),
    )?)
}

/// Writes a withdrawn record for this device's row for one gateway and plugin. False when there is
/// no live row to withdraw.
fn withdraw_row(
    conn: &Connection,
    ctx: &Ctx,
    gateway: DeviceId,
    plugin_id: &str,
    now_ms: i64,
) -> Result<bool, Error> {
    let Some(stored) = stored_rule(conn, gateway, plugin_id, ctx.device_id)? else {
        return Ok(false);
    };
    if stored.withdrawn {
        return Ok(false);
    }
    let record = PhoneRuleSetRecord {
        gateway_device_id: gateway,
        plugin_id: plugin_id.to_owned(),
        plugin_name: stored.plugin_name,
        writer_device_id: ctx.device_id,
        logical_revision: next_revision(Some(stored.revision), now_ms)?,
        withdrawn: true,
        rule_set: serde_json::Value::Null,
    };
    publish(conn, ctx, &PrivatePayload::PhoneRuleSet(record))?;
    Ok(true)
}

/// Devices whose rule sets this device still has live for one plugin.
fn live_gateways(
    conn: &Connection,
    writer: DeviceId,
    plugin_id: &str,
) -> Result<Vec<DeviceId>, Error> {
    let mut statement = conn.prepare(
        "SELECT gateway_device_id FROM phone_rule_sets WHERE writer_device_id=? AND plugin_id=? AND withdrawn=0 ORDER BY gateway_device_id",
    )?;
    let rows = statement.query_map(params![writer.to_string(), plugin_id], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|row| {
        let text = row?;
        text.parse::<DeviceId>().map_err(|_| Error::Database)
    })
    .collect()
}

impl Client {
    /// Gateway only. Publishes this device's capability when none is stored for the active epoch,
    /// or when the last publication is at least `PHONE_RULES_REPUBLISH_FLOOR_MS` old. Returns
    /// false when nothing was enqueued, including when keys are unavailable or decoder recovery
    /// is still pending; the gateway pass calls this unconditionally and retries on a later pass.
    pub fn publish_phone_rules_capability(&self, now_ms: i64) -> Result<bool, Error> {
        let mut guard = self.lock()?;
        match ensure_recovery_complete(&guard) {
            Ok(()) => {}
            Err(Error::RecoveryPending) => return Ok(false),
            Err(error) => return Err(error),
        }
        let (conn, ctx) = guard.parts();
        let Ok(epoch) = active_epoch(&ctx) else {
            return Ok(false);
        };
        if !capability_due(conn, &ctx, epoch, now_ms)? {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !capability_due(&tx, &ctx, epoch, now_ms)? {
            return Ok(false);
        }
        publish(
            &tx,
            &ctx,
            &PrivatePayload::PhoneRulesCapability(PhoneRulesCapability {
                version: PHONE_RULES_CAPABILITY_VERSION,
            }),
        )?;
        set_meta(&tx, CAPABILITY_PUBLISHED_AT, &now_ms.to_string())?;
        tx.commit()?;
        Ok(true)
    }

    /// Writes this device's rule set for one plugin on one gateway. The gateway must have published
    /// its capability. An identical live set writes nothing.
    pub fn set_phone_rule_set(
        &self,
        gateway: DeviceId,
        plugin_id: &str,
        plugin_name: &str,
        rule_set: &RuleSet,
        now_ms: i64,
    ) -> Result<PhoneRuleWrite, Error> {
        validate_rule_set(rule_set).map_err(|_| Error::InvalidRequest("phone rule set"))?;
        let rule_value =
            serde_json::to_value(rule_set).map_err(|_| Error::InvalidRequest("phone rule set"))?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        active_epoch(&ctx)?;
        if !gateway_has_capability(conn, gateway)? {
            return Err(Error::InvalidRequest("phone rules unsupported"));
        }
        let stored = stored_rule(conn, gateway, plugin_id, ctx.device_id)?;
        if let Some(row) = &stored
            && !row.withdrawn
            && row.plugin_name == plugin_name
            && row.rule_set == rule_value
        {
            return Ok(PhoneRuleWrite::Unchanged);
        }
        let revision = next_revision(stored.map(|row| row.revision), now_ms)?;
        let record = PhoneRuleSetRecord {
            gateway_device_id: gateway,
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            writer_device_id: ctx.device_id,
            logical_revision: revision,
            withdrawn: false,
            rule_set: rule_value,
        };
        record
            .validate()
            .map_err(|_| Error::InvalidRequest("phone rule set"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        publish(&tx, &ctx, &PrivatePayload::PhoneRuleSet(record))?;
        tx.commit()?;
        Ok(PhoneRuleWrite::Written {
            logical_revision: revision,
        })
    }

    /// Withdraws this device's live rule set for one plugin on one gateway. False when none is live.
    pub fn withdraw_phone_rule_set(
        &self,
        gateway: DeviceId,
        plugin_id: &str,
        now_ms: i64,
    ) -> Result<bool, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        active_epoch(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let withdrawn = withdraw_row(&tx, &ctx, gateway, plugin_id, now_ms)?;
        tx.commit()?;
        Ok(withdrawn)
    }

    /// Withdraws this device's live rule sets for one plugin on every gateway. Returns how many.
    pub fn withdraw_phone_rule_sets(&self, plugin_id: &str, now_ms: i64) -> Result<u32, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        active_epoch(&ctx)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut withdrawn = 0;
        for gateway in live_gateways(&tx, ctx.device_id, plugin_id)? {
            if withdraw_row(&tx, &ctx, gateway, plugin_id, now_ms)? {
                withdrawn += 1;
            }
        }
        tx.commit()?;
        Ok(withdrawn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone_rules::payload::PhoneRuleStateEntry;
    use crate::{ClientConfig, DatabaseKey, KeyProfile, VaultId};
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use uuid::Uuid;

    const PASSPHRASE: &str = "correct horse battery staple";
    const PLUGIN: &str = "dev.peppy.rules";

    fn unlocked_gateway(dir: &tempfile::TempDir) -> Client {
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key(PASSPHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let config = ClientConfig {
            database_path: dir.path().join("gateway.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        client.unlock(&profile, &header, PASSPHRASE).unwrap();
        client
    }

    #[test]
    fn gateway_state_and_match_helpers_are_visible_to_the_desktop_view() {
        let dir = tempfile::TempDir::new().unwrap();
        let client = unlocked_gateway(&dir);
        let gateway = client.lock().unwrap().config.device_id;
        let rule_set: RuleSet = serde_json::from_value(serde_json::json!({
            "rules": [{
                "id": "archive-known",
                "trigger": "messageReceived",
                "conditions": [{"type": "address", "anyOf": ["+15555550100"]}],
                "actions": ["archive"]
            }]
        }))
        .unwrap();
        assert!(client.publish_phone_rules_capability(1_000).unwrap());
        let written = client
            .set_phone_rule_set(gateway, PLUGIN, "Rules", &rule_set, 1_000)
            .unwrap();
        assert_eq!(
            written,
            PhoneRuleWrite::Written {
                logical_revision: 1_000
            }
        );
        {
            let mut guard = client.lock().unwrap();
            let (conn, ctx) = guard.parts();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            enqueue_state(
                &tx,
                &ctx,
                &PhoneRuleStateRecord {
                    gateway_device_id: gateway,
                    master_enabled: true,
                    entries: vec![PhoneRuleStateEntry {
                        plugin_id: PLUGIN.into(),
                        writer_device_id: gateway,
                        logical_revision: 1_000,
                        status: "active".into(),
                    }],
                    observed_at_ms: 1_000,
                },
            )
            .unwrap();
            enqueue_match(
                &tx,
                &ctx,
                &PhoneRuleMatchRecord {
                    gateway_device_id: gateway,
                    match_id: Uuid::from_u128(5),
                    plugin_id: PLUGIN.into(),
                    writer_device_id: gateway,
                    rule_id: "archive-known".into(),
                    trigger: "messageReceived".into(),
                    outcomes: vec!["archived".into()],
                    message_id: Some(peppy_domain::MessageId(Uuid::from_u128(6))),
                    command_id: None,
                    at_ms: 1_000,
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let view = client.phone_rule_set(gateway, PLUGIN).unwrap().unwrap();
        assert_eq!(view.status.as_deref(), Some("active"));
        assert_eq!(view.master_enabled, Some(true));
        let matches = client
            .phone_rule_matches(gateway, PLUGIN, None, 10)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].rule_id, "archive-known");
    }
}
