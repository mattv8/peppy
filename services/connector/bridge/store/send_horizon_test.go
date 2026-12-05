package store

import (
	"context"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

func TestSendHorizonSurvivesReopenAndClockRollback(t *testing.T) {
	ctx := context.Background()
	dir := filepath.Join(t.TempDir(), "store")
	h := openTestHost(t, dir, newKeyring(t, 31))
	id, err := uuid.NewV7()
	if err != nil {
		t.Fatal(err)
	}
	if fresh, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); err != nil || !fresh {
		t.Fatalf("begin: %v %v", fresh, err)
	}
	if err := h.FinishSend(ctx, id.String(), protocol.SendResult{RequestID: protocol.WireUUID(id.String()), Outcome: "unknown"}); err != nil {
		t.Fatal(err)
	}
	// Simulate a previously advanced durable cutoff, then reopening with a clock
	// earlier than that cutoff. The next admission must retire this row.
	ms := int64(id[0])<<40 | int64(id[1])<<32 | int64(id[2])<<24 | int64(id[3])<<16 | int64(id[4])<<8 | int64(id[5])
	db := h.(*hostDB).h.db
	if _, err := db.ExecContext(ctx, `UPDATE meta SET value = ? WHERE key = 'send_cutoff_ms'`, ms); err != nil {
		t.Fatal(err)
	}
	next, _ := uuid.NewV7()
	nextMS := uint64(ms + 1000)
	for i := 5; i >= 0; i-- {
		next[i] = byte(nextMS)
		nextMS >>= 8
	}
	if _, err := h.BeginSend(ctx, next.String(), "whatsapp", "acc"); err != nil {
		t.Fatal(err)
	}
	var count int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM sends WHERE request_id = ?`, id.String()).Scan(&count); err != nil || count != 0 {
		t.Fatalf("expired row count %d: %v", count, err)
	}
	if err := h.Close(); err != nil {
		t.Fatal(err)
	}
	h = openTestHost(t, dir, NewKeyring(testStoreKey(31)))
	if fresh, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); err == nil || fresh {
		t.Fatalf("retired replay admitted: %v %v", fresh, err)
	}
}

func TestV7CapacityIndependentAndReclaimed(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 33))
	db := h.(*hostDB).h.db
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < MaxSendRows; i++ {
		if _, err := tx.ExecContext(ctx, `INSERT INTO sends (request_id, network, account_id, state) VALUES (?, 'whatsapp', 'acc', 'finished')`, uuid.NewString()); err != nil {
			t.Fatal(err)
		}
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	if _, err := h.BeginSend(ctx, uuid.NewString(), "whatsapp", "acc"); !errors.Is(err, ErrLedgerFull) {
		t.Fatalf("legacy capacity: %v", err)
	}
	id, _ := uuid.NewV7()
	if fresh, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); err != nil || !fresh {
		t.Fatalf("v7 blocked by legacy capacity: %v %v", fresh, err)
	}
	if err := h.FinishSend(ctx, id.String(), protocol.SendResult{RequestID: protocol.WireUUID(id.String()), Outcome: "unknown"}); err != nil {
		t.Fatal(err)
	}
	tx, err = db.BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	for i := 1; i < MaxSendRows; i++ {
		id, _ := uuid.NewV7()
		if _, err := tx.ExecContext(ctx, `INSERT INTO sends (request_id, network, account_id, state, request_time_ms) VALUES (?, 'whatsapp', 'acc', 'finished', ?)`, id.String(), time.Now().UnixMilli()); err != nil {
			t.Fatal(err)
		}
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	extra, _ := uuid.NewV7()
	if _, err := h.BeginSend(ctx, extra.String(), "whatsapp", "acc"); !errors.Is(err, ErrLedgerFull) {
		t.Fatalf("v7 capacity: %v", err)
	}
	if _, err := db.ExecContext(ctx, `UPDATE meta SET value = ? WHERE key = 'send_cutoff_ms'`, time.Now().UnixMilli()+1); err != nil {
		t.Fatal(err)
	}
	next, _ := uuid.NewV7()
	ms := uint64(time.Now().UnixMilli() + 1000)
	for i := 5; i >= 0; i-- {
		next[i] = byte(ms)
		ms >>= 8
	}
	if fresh, err := h.BeginSend(ctx, next.String(), "whatsapp", "acc"); err != nil || !fresh {
		t.Fatalf("admission after retirement: %v %v", fresh, err)
	}
	var count int
	if err := db.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'send_v7_count'`).Scan(&count); err != nil || count != 1 {
		t.Fatalf("v7 count after retirement: %d %v", count, err)
	}
}

func TestExpiredInFlightIsNeverPruned(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 34))
	id, _ := uuid.NewV7()
	if _, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); err != nil {
		t.Fatal(err)
	}
	db := h.(*hostDB).h.db
	if _, err := db.ExecContext(ctx, `UPDATE meta SET value = ? WHERE key = 'send_cutoff_ms'`, time.Now().UnixMilli()+1); err != nil {
		t.Fatal(err)
	}
	if _, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); !errors.Is(err, ErrSendOutsideHorizon) {
		t.Fatalf("expired replay: %v", err)
	}
	inFlight, err := h.InFlightSends(ctx)
	if err != nil || len(inFlight) != 1 || inFlight[0] != id.String() {
		t.Fatalf("in-flight row: %v %v", inFlight, err)
	}
}

func TestUpgradeKeepsLegacyV7FenceAndFencesDowngrade(t *testing.T) {
	ctx := context.Background()
	dir := filepath.Join(t.TempDir(), "store")
	if err := ensureDir(dir); err != nil {
		t.Fatal(err)
	}
	k := newKeyring(t, 35)
	key, err := k.hostKey()
	if err != nil {
		t.Fatal(err)
	}
	defer clear(key)
	handle, err := openKeyed(ctx, filepath.Join(dir, hostFileName), key)
	if err != nil {
		t.Fatal(err)
	}
	for _, schema := range []string{hostMetaSchema, hostSchemaV2, `INSERT INTO meta (key, value) VALUES ('schema_version', 2)`} {
		if _, err := handle.db.ExecContext(ctx, schema); err != nil {
			t.Fatal(err)
		}
	}
	id, _ := uuid.NewV7()
	if _, err := handle.db.ExecContext(ctx, `INSERT INTO sends (request_id, network, account_id, state) VALUES (?, 'whatsapp', 'acc', 'finished')`, id.String()); err != nil {
		t.Fatal(err)
	}
	if err := handle.close(); err != nil {
		t.Fatal(err)
	}
	h := openTestHost(t, dir, k)
	db := h.(*hostDB).h.db
	var version int
	if err := db.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'schema_version'`).Scan(&version); err != nil || version <= 2 {
		t.Fatalf("old host version fence: %d %v", version, err)
	}
	if _, err := db.ExecContext(ctx, `UPDATE meta SET value = ? WHERE key = 'send_cutoff_ms'`, time.Now().UnixMilli()+1); err != nil {
		t.Fatal(err)
	}
	if _, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); !errors.Is(err, ErrSendOutsideHorizon) {
		t.Fatalf("legacy v7 replay: %v", err)
	}
	var count int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM sends WHERE request_id = ? AND request_time_ms IS NULL`, id.String()).Scan(&count); err != nil || count != 1 {
		t.Fatalf("legacy fence lost: %d %v", count, err)
	}
}

func TestV7FutureAndExpiredIDsRefused(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 32))
	for _, delta := range []time.Duration{-48 * time.Hour, 48 * time.Hour} {
		id := uuid.New()
		ms := uint64(time.Now().Add(delta).UnixMilli())
		for i := 5; i >= 0; i-- {
			id[i] = byte(ms)
			ms >>= 8
		}
		id[6] = id[6]&0x0f | 0x70
		if fresh, err := h.BeginSend(ctx, id.String(), "whatsapp", "acc"); err == nil || fresh {
			t.Fatalf("out-of-window id admitted: %v %v", fresh, err)
		}
	}
}
