//! Local tables for phone rules. Created with `IF NOT EXISTS` on every open, so no schema version
//! changes and older databases gain the tables without a migration.

use crate::Error;
use rusqlite::Connection;

const PHONE_RULES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS phone_rules_capabilities(
 device_id TEXT PRIMARY KEY, version INTEGER NOT NULL, key_epoch INTEGER NOT NULL,
 producer_sequence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phone_rule_sets(
 gateway_device_id TEXT NOT NULL, plugin_id TEXT NOT NULL, writer_device_id TEXT NOT NULL,
 plugin_name TEXT NOT NULL, logical_revision INTEGER NOT NULL, producer_sequence INTEGER NOT NULL,
 withdrawn INTEGER NOT NULL CHECK(withdrawn IN (0,1)), valid INTEGER NOT NULL CHECK(valid IN (0,1)),
 rule_set_json TEXT NOT NULL,
 PRIMARY KEY(gateway_device_id, plugin_id, writer_device_id)
);
CREATE TABLE IF NOT EXISTS phone_rule_states(
 gateway_device_id TEXT PRIMARY KEY, master_enabled INTEGER NOT NULL,
 entries_json TEXT NOT NULL, observed_at_ms INTEGER NOT NULL, producer_sequence INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phone_rule_matches(
 local_order INTEGER PRIMARY KEY AUTOINCREMENT, match_id TEXT NOT NULL UNIQUE,
 gateway_device_id TEXT NOT NULL, plugin_id TEXT NOT NULL, writer_device_id TEXT NOT NULL,
 rule_id TEXT NOT NULL, trigger TEXT NOT NULL, outcomes_json TEXT NOT NULL,
 message_id TEXT, command_id TEXT, at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS phone_rule_matches_entry
 ON phone_rule_matches(gateway_device_id, plugin_id, writer_device_id, at_ms, local_order);
CREATE TABLE IF NOT EXISTS phone_rule_local(
 plugin_id TEXT NOT NULL, writer_device_id TEXT NOT NULL,
 enabled INTEGER NOT NULL DEFAULT 1, seen_revision INTEGER NOT NULL DEFAULT 0,
 changed_at_ms INTEGER, send_power_notified INTEGER NOT NULL DEFAULT 0,
 send_power_opened INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(plugin_id, writer_device_id)
);
CREATE TABLE IF NOT EXISTS phone_rule_counts(
 plugin_id TEXT NOT NULL, writer_device_id TEXT NOT NULL, utc_day INTEGER NOT NULL,
 organized INTEGER NOT NULL DEFAULT 0, held INTEGER NOT NULL DEFAULT 0,
 refused INTEGER NOT NULL DEFAULT 0, matches_published INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(plugin_id, writer_device_id, utc_day)
);
CREATE TABLE IF NOT EXISTS phone_rule_send_marks(
 command_id TEXT PRIMARY KEY, outcome TEXT NOT NULL, at_ms INTEGER NOT NULL
);
";

/// Creates the phone rule tables and their index. Idempotent.
pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(PHONE_RULES_SCHEMA)?;
    Ok(())
}
