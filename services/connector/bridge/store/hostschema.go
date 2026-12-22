package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"log"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// hostSchemaVersion is the current host schema. Version 1 had no network or
// account columns and no schema_version row.
const hostSchemaVersion = 4

// hostMetaSchema holds the counters every version shares.
const hostMetaSchema = `
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
INSERT OR IGNORE INTO meta (key, value) VALUES ('next_seq', 1), ('acked_through', 0);
`

// hostSchemaV2 creates the original account-scoped tables on an empty database.
const hostSchemaV2 = `
CREATE TABLE events (
	seq INTEGER PRIMARY KEY,
	network TEXT NOT NULL,
	account_id TEXT NOT NULL,
	body BLOB NOT NULL
);
CREATE INDEX events_by_account ON events (network, account_id);
CREATE TABLE sends (
	request_id TEXT PRIMARY KEY,
	network TEXT NOT NULL,
	account_id TEXT NOT NULL,
	state TEXT NOT NULL CHECK (state IN ('in_flight', 'finished')),
	result BLOB
);
CREATE INDEX sends_by_account ON sends (network, account_id);
`

// hostUpgradeV1 adds the account columns to a version 1 host database. Existing
// send rows have no recorded account and stay unmatched by any purge.
const hostUpgradeV1 = `
ALTER TABLE events ADD COLUMN network TEXT NOT NULL DEFAULT '';
ALTER TABLE events ADD COLUMN account_id TEXT NOT NULL DEFAULT '';
ALTER TABLE sends ADD COLUMN network TEXT NOT NULL DEFAULT '';
ALTER TABLE sends ADD COLUMN account_id TEXT NOT NULL DEFAULT '';
CREATE INDEX events_by_account ON events (network, account_id);
CREATE INDEX sends_by_account ON sends (network, account_id);
`

// Old rows, including any v7 IDs accepted by older hosts, remain permanent fences.
// The accounting reservation below must match maxSendResultBytes in hostdb.go.
const hostUpgradeV2 = `
ALTER TABLE sends ADD COLUMN request_time_ms INTEGER;
CREATE INDEX sends_by_request_time ON sends (request_time_ms) WHERE request_time_ms IS NOT NULL AND state = 'finished';
INSERT INTO meta (key, value) VALUES
 ('send_cutoff_ms', 0),
 ('send_legacy_count', (SELECT COUNT(*) FROM sends)),
 ('send_legacy_bytes', (SELECT COALESCE(SUM(LENGTH(CAST(request_id AS BLOB)) + LENGTH(CAST(network AS BLOB)) + LENGTH(CAST(account_id AS BLOB)) + 1536), 0) FROM sends)),
 ('send_v7_count', 0), ('send_v7_bytes', 0);
CREATE TRIGGER sends_insert_accounting AFTER INSERT ON sends BEGIN
 UPDATE meta SET value = value + 1 WHERE key = CASE WHEN NEW.request_time_ms IS NULL THEN 'send_legacy_count' ELSE 'send_v7_count' END;
 UPDATE meta SET value = value + LENGTH(CAST(NEW.request_id AS BLOB)) + LENGTH(CAST(NEW.network AS BLOB)) + LENGTH(CAST(NEW.account_id AS BLOB)) + 1536
  WHERE key = CASE WHEN NEW.request_time_ms IS NULL THEN 'send_legacy_bytes' ELSE 'send_v7_bytes' END;
END;
CREATE TRIGGER sends_delete_accounting AFTER DELETE ON sends BEGIN
 UPDATE meta SET value = value - 1 WHERE key = CASE WHEN OLD.request_time_ms IS NULL THEN 'send_legacy_count' ELSE 'send_v7_count' END;
 UPDATE meta SET value = value - LENGTH(CAST(OLD.request_id AS BLOB)) - LENGTH(CAST(OLD.network AS BLOB)) - LENGTH(CAST(OLD.account_id AS BLOB)) - 1536
  WHERE key = CASE WHEN OLD.request_time_ms IS NULL THEN 'send_legacy_bytes' ELSE 'send_v7_bytes' END;
END;
CREATE TRIGGER sends_update_accounting AFTER UPDATE OF network, account_id ON sends BEGIN
 UPDATE meta SET value = value + LENGTH(CAST(NEW.network AS BLOB)) + LENGTH(CAST(NEW.account_id AS BLOB)) - LENGTH(CAST(OLD.network AS BLOB)) - LENGTH(CAST(OLD.account_id AS BLOB))
  WHERE key = CASE WHEN NEW.request_time_ms IS NULL THEN 'send_legacy_bytes' ELSE 'send_v7_bytes' END;
END;
`

// migrateHost brings the host database to hostSchemaVersion in one transaction.
func migrateHost(ctx context.Context, db *sql.DB) error {
	if _, err := db.ExecContext(ctx, hostMetaSchema); err != nil {
		return fmt.Errorf("store: host meta: %w", err)
	}
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()

	version, err := readHostSchemaVersion(ctx, tx)
	if err != nil {
		return err
	}
	switch {
	case version > hostSchemaVersion:
		return fmt.Errorf("store: host schema version %d is newer than %d", version, hostSchemaVersion)
	case version == 0:
		if _, err := tx.ExecContext(ctx, hostSchemaV2); err != nil {
			return fmt.Errorf("store: host schema: %w", err)
		}
	case version == 1:
		if err := upgradeHostV1(ctx, tx); err != nil {
			return fmt.Errorf("store: host schema upgrade: %w", err)
		}
	}
	if version < 3 {
		if _, err := tx.ExecContext(ctx, hostUpgradeV2); err != nil {
			return fmt.Errorf("store: host schema upgrade v3: %w", err)
		}
	}
	if version < 4 {
		if err := upgradeHostV3(ctx, tx); err != nil {
			return fmt.Errorf("store: host schema upgrade v4: %w", err)
		}
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', ?)`, hostSchemaVersion); err != nil {
		return err
	}
	return tx.Commit()
}

func upgradeHostV3(ctx context.Context, tx *sql.Tx) error {
	if _, err := tx.ExecContext(ctx, `
CREATE TABLE events_quarantine (
 seq INTEGER PRIMARY KEY, network TEXT NOT NULL, account_id TEXT NOT NULL,
 body BLOB NOT NULL, reason TEXT NOT NULL
);
CREATE INDEX events_quarantine_by_account ON events_quarantine (network, account_id);
`); err != nil {
		return err
	}
	type legacyEvent struct {
		seq                int64
		network, accountID string
		body               []byte
	}
	rows, err := tx.QueryContext(ctx, `SELECT seq, network, account_id, body FROM events ORDER BY seq`)
	if err != nil {
		return err
	}
	var events []legacyEvent
	for rows.Next() {
		var event legacyEvent
		if err := rows.Scan(&event.seq, &event.network, &event.accountID, &event.body); err != nil {
			_ = rows.Close()
			return err
		}
		events = append(events, event)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return err
	}
	if err := rows.Close(); err != nil {
		return err
	}
	for _, event := range events {
		var ev protocol.Event
		if err := json.Unmarshal(event.body, &ev); err != nil {
			return fmt.Errorf("event %d: %w", event.seq, err)
		}
		ev.Seq = protocol.DecimalU64(event.seq)
		if err := ev.Validate(); err != nil {
			if _, insertErr := tx.ExecContext(ctx, `INSERT INTO events_quarantine (seq, network, account_id, body, reason) VALUES (?, ?, ?, ?, ?)`, event.seq, event.network, event.accountID, event.body, err.Error()); insertErr != nil {
				return insertErr
			}
			if _, deleteErr := tx.ExecContext(ctx, `DELETE FROM events WHERE seq = ?`, event.seq); deleteErr != nil {
				return deleteErr
			}
			log.Printf("store: quarantined legacy event seq=%d reason=%q", event.seq, err.Error())
		}
	}
	return nil
}

// readHostSchemaVersion returns 0 for an empty database and 1 for a database
// with an events table but no schema_version row.
func readHostSchemaVersion(ctx context.Context, tx *sql.Tx) (int64, error) {
	var version int64
	err := tx.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'schema_version'`).Scan(&version)
	if err == nil {
		return version, nil
	}
	if !errors.Is(err, sql.ErrNoRows) {
		return 0, err
	}
	var tables int
	if err := tx.QueryRowContext(ctx,
		`SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'events'`).Scan(&tables); err != nil {
		return 0, err
	}
	if tables == 1 {
		return 1, nil
	}
	return 0, nil
}

// upgradeHostV1 adds the columns and backfills each event's network and account
// from its stored body.
func upgradeHostV1(ctx context.Context, tx *sql.Tx) error {
	if _, err := tx.ExecContext(ctx, hostUpgradeV1); err != nil {
		return err
	}
	type legacyEvent struct {
		seq int64
		ev  protocol.Event
	}
	var events []legacyEvent
	rows, err := tx.QueryContext(ctx, `SELECT seq, body FROM events`)
	if err != nil {
		return err
	}
	for rows.Next() {
		var seq int64
		var body []byte
		if err := rows.Scan(&seq, &body); err != nil {
			_ = rows.Close()
			return err
		}
		var ev protocol.Event
		if err := json.Unmarshal(body, &ev); err != nil {
			_ = rows.Close()
			return fmt.Errorf("event %d: %w", seq, err)
		}
		events = append(events, legacyEvent{seq: seq, ev: ev})
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return err
	}
	if err := rows.Close(); err != nil {
		return err
	}
	for _, e := range events {
		if _, err := tx.ExecContext(ctx,
			`UPDATE events SET network = ?, account_id = ? WHERE seq = ?`,
			e.ev.Network, e.ev.AccountID, e.seq); err != nil {
			return err
		}
	}
	return nil
}
