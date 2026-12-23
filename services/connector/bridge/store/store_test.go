package store

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/google/uuid"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

const plainMarker = "PLAINTEXT-MARKER-7f3a"

func testStoreKey(seed byte) []byte {
	key := make([]byte, keyLen)
	for i := range key {
		key[i] = seed + byte(i)
	}
	return key
}

func newKeyring(t *testing.T, seed byte) *Keyring {
	t.Helper()
	k := NewKeyring(testStoreKey(seed))
	t.Cleanup(func() { _ = k.Close() })
	return k
}

func openTestAccounts(t *testing.T, dir string, k *Keyring) Accounts {
	t.Helper()
	a, err := OpenAccounts(dir, k)
	if err != nil {
		t.Fatalf("OpenAccounts: %v", err)
	}
	t.Cleanup(func() { _ = a.(io.Closer).Close() })
	return a
}

func accountPath(t *testing.T, a Accounts, kind, network, id string) string {
	t.Helper()
	return a.(*accountStore).dbPath(kind, network, id)
}

func writeMarker(t *testing.T, db *sql.DB, value string) {
	t.Helper()
	if _, err := db.Exec(`CREATE TABLE IF NOT EXISTS notes (v TEXT NOT NULL)`); err != nil {
		t.Fatalf("create table: %v", err)
	}
	if _, err := db.Exec(`INSERT INTO notes (v) VALUES (?)`, value); err != nil {
		t.Fatalf("insert: %v", err)
	}
}

func readMarkers(t *testing.T, db *sql.DB) []string {
	t.Helper()
	rows, err := db.Query(`SELECT v FROM notes ORDER BY v`)
	if err != nil {
		t.Fatalf("select: %v", err)
	}
	defer rows.Close()
	var out []string
	for rows.Next() {
		var v string
		if err := rows.Scan(&v); err != nil {
			t.Fatalf("scan: %v", err)
		}
		out = append(out, v)
	}
	if err := rows.Err(); err != nil {
		t.Fatalf("rows: %v", err)
	}
	return out
}

func TestWrongKeyFails(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 1))
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatalf("OpenAccount: %v", err)
	}
	writeMarker(t, db, plainMarker)
	if err := a.(io.Closer).Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	wrong := openTestAccounts(t, dir, newKeyring(t, 99))
	if _, err := wrong.OpenAccount(ctx, "whatsapp", "acc-1"); err == nil {
		t.Fatal("OpenAccount with the wrong store key succeeded")
	}

	right := openTestAccounts(t, dir, newKeyring(t, 1))
	db, err = right.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatalf("reopen with the right key: %v", err)
	}
	if got := readMarkers(t, db); len(got) != 1 || got[0] != plainMarker {
		t.Fatalf("reopen read %q", got)
	}
}

func TestPlainSQLiteReadFails(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 2))
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatalf("OpenAccount: %v", err)
	}
	writeMarker(t, db, plainMarker)
	path := accountPath(t, a, accountKind, "whatsapp", "acc-1")
	if err := a.(io.Closer).Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	header := make([]byte, 16)
	f, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.ReadFull(f, header); err != nil {
		f.Close()
		t.Fatalf("read database header: %v", err)
	}
	_ = f.Close()
	if string(header) == "SQLite format 3\x00" {
		t.Fatal("database header is plaintext SQLite")
	}

	// The same driver without a key is a plain SQLite read and must fail.
	plain, err := sql.Open("sqlite3", path)
	if err != nil {
		t.Fatal(err)
	}
	defer plain.Close()
	var count int
	if err := plain.QueryRow(`SELECT COUNT(*) FROM sqlite_master`).Scan(&count); err == nil {
		t.Fatal("plain SQLite read of the encrypted file succeeded")
	}
}

func TestNoPlaintextOnDisk(t *testing.T) {
	root := t.TempDir()
	dir := filepath.Join(root, "store")
	ctx := context.Background()
	k := newKeyring(t, 3)
	a := openTestAccounts(t, dir, k)
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatalf("OpenAccount: %v", err)
	}
	writeMarker(t, db, plainMarker)
	if _, err := db.Exec(`PRAGMA wal_checkpoint(TRUNCATE)`); err != nil {
		t.Fatalf("checkpoint: %v", err)
	}
	writeMarker(t, db, plainMarker+"-after-checkpoint")

	host, err := OpenHostDB(dir, k)
	if err != nil {
		t.Fatalf("OpenHostDB: %v", err)
	}
	ev := protocol.Event{
		Network:   "whatsapp",
		AccountID: "acc-1",
		Kind:      "message",
		Payload:   json.RawMessage(`{"text":"` + plainMarker + `"}`),
	}
	if _, err := host.AppendEvent(ctx, ev); err != nil {
		t.Fatalf("AppendEvent: %v", err)
	}
	if err := host.Close(); err != nil {
		t.Fatal(err)
	}

	var files int
	err = filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		files++
		data, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		if bytes.Contains(data, []byte(plainMarker)) {
			t.Errorf("plaintext marker found in %s", path)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if files < 3 {
		t.Fatalf("scanned %d files; expected the database, its WAL and the host store", files)
	}
}

func TestFileModes(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 4))
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatal(err)
	}
	writeMarker(t, db, "mode")
	info, err := os.Stat(dir)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o700 {
		t.Fatalf("directory mode %o", info.Mode().Perm())
	}
	path := accountPath(t, a, accountKind, "whatsapp", "acc-1")
	for _, suffix := range []string{"", "-wal", "-shm"} {
		info, err := os.Stat(path + suffix)
		if err != nil {
			t.Fatalf("stat %s: %v", suffix, err)
		}
		if info.Mode().Perm() != 0o600 {
			t.Fatalf("%s mode %o", suffix, info.Mode().Perm())
		}
	}
}

func TestDeleteOneAccountKeepsAnother(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 5))
	for _, id := range []string{"acc-1", "acc-2"} {
		db, err := a.OpenAccount(ctx, "whatsapp", id)
		if err != nil {
			t.Fatal(err)
		}
		writeMarker(t, db, id+"-"+plainMarker)
	}
	if err := a.DeleteAccount(ctx, "whatsapp", "acc-1"); err != nil {
		t.Fatalf("DeleteAccount: %v", err)
	}
	gone := accountPath(t, a, accountKind, "whatsapp", "acc-1")
	for _, suffix := range []string{"", "-wal", "-shm"} {
		if _, err := os.Stat(gone + suffix); !errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("%s%s still exists: %v", gone, suffix, err)
		}
	}
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-2")
	if err != nil {
		t.Fatal(err)
	}
	if got := readMarkers(t, db); len(got) != 1 || got[0] != "acc-2-"+plainMarker {
		t.Fatalf("surviving account read %q", got)
	}
}

// Network libraries such as whatsmeow refuse a store whose connections do not enforce foreign keys.
func TestAccountConnectionsEnforceForeignKeys(t *testing.T) {
	ctx := context.Background()
	a := openTestAccounts(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 6))
	opened := map[string]func() (*sql.DB, error){
		"account": func() (*sql.DB, error) { return a.OpenAccount(ctx, "whatsapp", "acc-1") },
		"pending": func() (*sql.DB, error) { return a.OpenPending(ctx, "whatsapp", uuid.NewString()) },
	}
	for kind, open := range opened {
		db, err := open()
		if err != nil {
			t.Fatalf("open %s: %v", kind, err)
		}
		var enabled int
		if err := db.QueryRowContext(ctx, "PRAGMA foreign_keys").Scan(&enabled); err != nil {
			t.Fatalf("%s foreign_keys: %v", kind, err)
		}
		if enabled != 1 {
			t.Fatalf("%s connection has foreign_keys=%d, want 1", kind, enabled)
		}
	}
}

func TestPendingPromotion(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 6))
	pending, err := a.OpenPending(ctx, "whatsapp", "login-1")
	if err != nil {
		t.Fatalf("OpenPending: %v", err)
	}
	writeMarker(t, pending, plainMarker)
	pendingFile := accountPath(t, a, pendingKind, "whatsapp", "login-1")

	if err := a.PromotePending(ctx, "whatsapp", "login-1", "acc-1"); err != nil {
		t.Fatalf("PromotePending: %v", err)
	}
	if _, err := os.Stat(pendingFile); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("pending file still exists: %v", err)
	}
	db, err := a.OpenAccount(ctx, "whatsapp", "acc-1")
	if err != nil {
		t.Fatalf("OpenAccount after promotion: %v", err)
	}
	if got := readMarkers(t, db); len(got) != 1 || got[0] != plainMarker {
		t.Fatalf("promoted account read %q", got)
	}
	if err := a.PromotePending(ctx, "whatsapp", "login-1", "acc-1"); !errors.Is(err, ErrNoPending) {
		t.Fatalf("second promotion: %v, want ErrNoPending", err)
	}
}

func TestPromotionRefusesExistingAccount(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 7))
	if _, err := a.OpenAccount(ctx, "whatsapp", "acc-1"); err != nil {
		t.Fatal(err)
	}
	if _, err := a.OpenPending(ctx, "whatsapp", "login-1"); err != nil {
		t.Fatal(err)
	}
	if err := a.PromotePending(ctx, "whatsapp", "login-1", "acc-1"); !errors.Is(err, ErrAccountExists) {
		t.Fatalf("promotion onto an existing account: %v, want ErrAccountExists", err)
	}
}

func TestDeletePendingRemovesStore(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	a := openTestAccounts(t, dir, newKeyring(t, 8))
	if _, err := a.OpenPending(ctx, "whatsapp", "login-1"); err != nil {
		t.Fatal(err)
	}
	if err := a.DeletePending(ctx, "whatsapp", "login-1"); err != nil {
		t.Fatalf("DeletePending: %v", err)
	}
	if _, err := os.Stat(accountPath(t, a, pendingKind, "whatsapp", "login-1")); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("pending store still exists: %v", err)
	}
}

func TestKeyringCloseZeroizes(t *testing.T) {
	key := testStoreKey(9)
	k := NewKeyring(key)
	if _, err := k.accountKey("whatsapp", "acc-1"); err != nil {
		t.Fatal(err)
	}
	if err := k.Close(); err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(key, make([]byte, keyLen)) {
		t.Fatal("caller's store key slice not zeroized")
	}
	if !bytes.Equal(k.storeKey, make([]byte, keyLen)) {
		t.Fatal("internal store key not zeroized")
	}
	if _, err := k.accountKey("whatsapp", "acc-1"); !errors.Is(err, ErrKeyringClosed) {
		t.Fatalf("derive after close: %v", err)
	}
}

func TestKeyDerivationSeparatesDomains(t *testing.T) {
	k := newKeyring(t, 10)
	account, _ := k.accountKey("whatsapp", "x")
	pending, _ := k.pendingKey("whatsapp", "x")
	host, _ := k.hostKey()
	if bytes.Equal(account, pending) || bytes.Equal(account, host) || bytes.Equal(pending, host) {
		t.Fatal("derived keys collide across domains")
	}
	again, _ := k.accountKey("whatsapp", "x")
	if !bytes.Equal(account, again) {
		t.Fatal("derivation is not deterministic")
	}
}

func TestIdentifiersAreChecked(t *testing.T) {
	a := openTestAccounts(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 11))
	for _, id := range []string{"", "a\x00b", strings.Repeat("x", maxNameBytes+1)} {
		if _, err := a.OpenAccount(context.Background(), "whatsapp", id); err == nil {
			t.Fatalf("account id %q accepted", id)
		}
	}
}

func testEvent(payload string) protocol.Event {
	return protocol.Event{
		Network:   "whatsapp",
		AccountID: "acc-1",
		Kind:      "message",
		Payload:   json.RawMessage(`{"text":"` + payload + `"}`),
	}
}

func openTestHost(t *testing.T, dir string, k *Keyring) HostDB {
	t.Helper()
	h, err := OpenHostDB(dir, k)
	if err != nil {
		t.Fatalf("OpenHostDB: %v", err)
	}
	t.Cleanup(func() { _ = h.Close() })
	return h
}

func TestHostDBAppendPendingAckRedelivery(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	k := newKeyring(t, 12)
	h := openTestHost(t, dir, k)
	for i := 1; i <= 3; i++ {
		seq, err := h.AppendEvent(ctx, testEvent("e"))
		if err != nil {
			t.Fatalf("AppendEvent: %v", err)
		}
		if seq != uint64(i) {
			t.Fatalf("seq %d, want %d", seq, i)
		}
	}
	pending, err := h.Pending(ctx, 0, 10)
	if err != nil {
		t.Fatal(err)
	}
	if len(pending) != 3 || pending[0].Seq != 1 || pending[2].Seq != 3 {
		t.Fatalf("pending %+v", pending)
	}
	if pending[0].Body.Seq != 1 || pending[0].Body.Kind != "message" {
		t.Fatalf("stored body %+v", pending[0].Body)
	}

	if err := h.AckThrough(ctx, 2); err != nil {
		t.Fatalf("AckThrough: %v", err)
	}
	if err := h.AckThrough(ctx, 2); err != nil {
		t.Fatalf("repeated ack: %v", err)
	}
	if err := h.AckThrough(ctx, 99); !errors.Is(err, ErrAckAhead) {
		t.Fatalf("ack beyond appended: %v", err)
	}
	pending, _ = h.Pending(ctx, 0, 10)
	if len(pending) != 1 || pending[0].Seq != 3 {
		t.Fatalf("after ack pending %+v", pending)
	}

	// Redelivery after a restart: the unacked event comes back in order.
	if err := h.Close(); err != nil {
		t.Fatal(err)
	}
	h = openTestHost(t, dir, NewKeyring(testStoreKey(12)))
	pending, err = h.Pending(ctx, 2, 10)
	if err != nil || len(pending) != 1 || pending[0].Seq != 3 {
		t.Fatalf("redelivery %+v %v", pending, err)
	}
	seq, err := h.AppendEvent(ctx, testEvent("after-restart"))
	if err != nil || seq != 4 {
		t.Fatalf("sequence after reopen: %d %v", seq, err)
	}
}

func TestHostDBEventCountBound(t *testing.T) {
	if testing.Short() {
		t.Skip("writes 10,000 durable events")
	}
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	h := openTestHost(t, dir, newKeyring(t, 13))
	for i := 0; i < MaxHostEvents; i++ {
		if _, err := h.AppendEvent(ctx, testEvent("n")); err != nil {
			t.Fatalf("append %d: %v", i, err)
		}
	}
	if _, err := h.AppendEvent(ctx, testEvent("overflow")); !errors.Is(err, ErrFull) {
		t.Fatalf("append past the count bound: %v, want ErrFull", err)
	}
	if err := h.AckThrough(ctx, 1); err != nil {
		t.Fatal(err)
	}
	if _, err := h.AppendEvent(ctx, testEvent("after-ack")); err != nil {
		t.Fatalf("append after ack: %v", err)
	}
}

func TestHostDBByteBound(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	h := openTestHost(t, dir, newKeyring(t, 14))
	big := strings.Repeat("b", protocol.EventPayloadMaxBytes-64)
	appended := 0
	for {
		_, err := h.AppendEvent(ctx, testEvent(big))
		if errors.Is(err, ErrFull) {
			break
		}
		if err != nil {
			t.Fatalf("append: %v", err)
		}
		appended++
		if appended > MaxHostEvents {
			t.Fatal("byte bound never reached")
		}
	}
	if appended < 100 || appended*(protocol.EventPayloadMaxBytes-64) > MaxHostBytes {
		t.Fatalf("appended %d large events before ErrFull", appended)
	}
}

func TestBeginSendIsIdempotent(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 15))
	id := uuid.NewString()
	fresh, err := h.BeginSend(ctx, id, "whatsapp", "acc-1")
	if err != nil || !fresh {
		t.Fatalf("first BeginSend: fresh=%v err=%v", fresh, err)
	}
	fresh, err = h.BeginSend(ctx, id, "whatsapp", "acc-1")
	if err != nil || fresh {
		t.Fatalf("second BeginSend: fresh=%v err=%v, want fresh=false", fresh, err)
	}
	remote := "remote-1"
	result := protocol.SendResult{RequestID: protocol.WireUUID(id), Outcome: "sent", RemoteID: &remote}
	if err := h.FinishSend(ctx, id, result); err != nil {
		t.Fatalf("FinishSend: %v", err)
	}
	if err := h.FinishSend(ctx, id, result); err != nil {
		t.Fatalf("repeated FinishSend: %v", err)
	}
	fresh, err = h.BeginSend(ctx, id, "whatsapp", "acc-1")
	if err != nil || fresh {
		t.Fatalf("BeginSend after finish: fresh=%v err=%v", fresh, err)
	}
	unknown := uuid.NewString()
	result.RequestID = protocol.WireUUID(unknown)
	if err := h.FinishSend(ctx, unknown, result); !errors.Is(err, ErrUnknownSend) {
		t.Fatalf("FinishSend unknown: %v", err)
	}
	if _, err := h.BeginSend(ctx, "not-a-uuid", "whatsapp", "acc-1"); err == nil {
		t.Fatal("non-UUID request id accepted")
	}
}

func TestInFlightSendsAfterReopen(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	k := newKeyring(t, 16)
	h := openTestHost(t, dir, k)
	inFlight := uuid.NewString()
	finished := uuid.NewString()
	for _, id := range []string{inFlight, finished} {
		if _, err := h.BeginSend(ctx, id, "whatsapp", "acc-1"); err != nil {
			t.Fatal(err)
		}
	}
	result := protocol.SendResult{RequestID: protocol.WireUUID(finished), Outcome: "failed"}
	code := "rejected"
	result.ErrorCode = &code
	if err := h.FinishSend(ctx, finished, result); err != nil {
		t.Fatal(err)
	}
	if err := h.Close(); err != nil {
		t.Fatal(err)
	}

	h = openTestHost(t, dir, NewKeyring(testStoreKey(16)))
	got, err := h.InFlightSends(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 || got[0] != inFlight {
		t.Fatalf("in-flight after reopen: %v, want [%s]", got, inFlight)
	}
}

// quarantinedEvent is a legacy event row moved out of the pending queue during schema migration.
type quarantinedEvent struct {
	Seq       uint64
	Network   string
	AccountID string
	Body      []byte
	Reason    string
}

// quarantinedEvents returns all quarantined legacy event rows in sequence order.
func quarantinedEvents(t *testing.T, db HostDB) []quarantinedEvent {
	t.Helper()
	h, ok := db.(*hostDB)
	if !ok {
		t.Fatal("quarantine inspection requires the SQLite host store")
	}
	rows, err := h.h.db.Query(`SELECT seq, network, account_id, body, reason FROM events_quarantine ORDER BY seq`)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	var events []quarantinedEvent
	for rows.Next() {
		var event quarantinedEvent
		if err := rows.Scan(&event.Seq, &event.Network, &event.AccountID, &event.Body, &event.Reason); err != nil {
			t.Fatal(err)
		}
		events = append(events, event)
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}
	return events
}

func eventFor(network, accountID string) protocol.Event {
	ev := testEvent("x")
	ev.Network = network
	ev.AccountID = accountID
	return ev
}

func TestBeginSendRefusesWhenLedgerFull(t *testing.T) {
	if testing.Short() {
		t.Skip("writes 10,000 durable send rows")
	}
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 20))
	first := uuid.NewString()
	if fresh, err := h.BeginSend(ctx, first, "whatsapp", "acc-1"); err != nil || !fresh {
		t.Fatalf("first BeginSend: fresh=%v err=%v", fresh, err)
	}
	for i := 1; i < MaxSendRows; i++ {
		if _, err := h.BeginSend(ctx, uuid.NewString(), "whatsapp", "acc-1"); err != nil {
			t.Fatalf("BeginSend %d: %v", i, err)
		}
	}
	if _, err := h.BeginSend(ctx, uuid.NewString(), "whatsapp", "acc-1"); !errors.Is(err, ErrLedgerFull) {
		t.Fatalf("BeginSend past the row cap: %v, want ErrLedgerFull", err)
	}
	fresh, err := h.BeginSend(ctx, first, "whatsapp", "acc-1")
	if err != nil || fresh {
		t.Fatalf("dedup on a full ledger: fresh=%v err=%v, want fresh=false", fresh, err)
	}
	inFlight, err := h.InFlightSends(ctx)
	if err != nil || len(inFlight) != MaxSendRows {
		t.Fatalf("rows after refusal: %d %v, want %d (no pruning)", len(inFlight), err, MaxSendRows)
	}
}

func TestPurgeAccountKeepsOtherAccounts(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	h := openTestHost(t, dir, newKeyring(t, 21))
	for _, ev := range []protocol.Event{
		eventFor("whatsapp", "acc-a"),
		eventFor("whatsapp", "acc-b"),
		eventFor("whatsapp", "acc-a"),
		eventFor("signal", "acc-a"),
	} {
		if _, err := h.AppendEvent(ctx, ev); err != nil {
			t.Fatalf("AppendEvent: %v", err)
		}
	}
	sendA, sendB := uuid.NewString(), uuid.NewString()
	if _, err := h.BeginSend(ctx, sendA, "whatsapp", "acc-a"); err != nil {
		t.Fatal(err)
	}
	if _, err := h.BeginSend(ctx, sendB, "whatsapp", "acc-b"); err != nil {
		t.Fatal(err)
	}

	if err := h.PurgeAccount(ctx, "whatsapp", "acc-a"); err != nil {
		t.Fatalf("PurgeAccount: %v", err)
	}
	pending, err := h.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 2 || pending[0].Body.AccountID != "acc-b" || pending[1].Body.Network != "signal" {
		t.Fatalf("pending after purge: %+v %v", pending, err)
	}
	inFlight, err := h.InFlightSends(ctx)
	if err != nil || len(inFlight) != 1 || inFlight[0] != sendB {
		t.Fatalf("in-flight after purge: %v %v, want [%s]", inFlight, err, sendB)
	}
	if fresh, err := h.BeginSend(ctx, sendA, "whatsapp", "acc-a"); err != nil || fresh {
		t.Fatalf("purged send must remain fenced: fresh=%v err=%v", fresh, err)
	}
	var network, account, state string
	var result []byte
	if err := h.(*hostDB).h.db.QueryRowContext(ctx,
		`SELECT network, account_id, state, result FROM sends WHERE request_id = ?`, sendA,
	).Scan(&network, &account, &state, &result); err != nil || network != "" || account != "" || state != "finished" || result != nil {
		t.Fatalf("purged send tombstone: network=%q account=%q state=%q result=%q err=%v", network, account, state, result, err)
	}

	if err := h.Close(); err != nil {
		t.Fatal(err)
	}
	h = openTestHost(t, dir, NewKeyring(testStoreKey(21)))
	pending, err = h.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 2 {
		t.Fatalf("pending after reopen: %+v %v", pending, err)
	}
	for _, ev := range pending {
		if ev.Body.Network == "whatsapp" && ev.Body.AccountID == "acc-a" {
			t.Fatal("purged account's event survived reopen")
		}
	}
	inFlight, err = h.InFlightSends(ctx)
	if err != nil || len(inFlight) != 1 || inFlight[0] != sendB {
		t.Fatalf("in-flight after reopen: %v %v", inFlight, err)
	}
	if fresh, err := h.BeginSend(ctx, sendA, "whatsapp", "acc-a"); err != nil || fresh {
		t.Fatalf("purged send must remain fenced after reopen: fresh=%v err=%v", fresh, err)
	}
}

// legacyHostSchema is the host schema before the network and account columns.
const legacyHostSchema = `
CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
INSERT INTO meta (key, value) VALUES ('next_seq', 3), ('acked_through', 0);
CREATE TABLE events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
CREATE TABLE sends (
	request_id TEXT PRIMARY KEY,
	state TEXT NOT NULL CHECK (state IN ('in_flight', 'finished')),
	result BLOB
);
`

func TestHostDBMigratesPreviousSchema(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "store")
	ctx := context.Background()
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	k := newKeyring(t, 22)
	hostKey, err := k.hostKey()
	if err != nil {
		t.Fatal(err)
	}
	legacy, err := openKeyed(ctx, filepath.Join(dir, hostFileName), hostKey)
	clear(hostKey)
	if err != nil {
		t.Fatalf("open legacy: %v", err)
	}
	if _, err := legacy.db.Exec(legacyHostSchema); err != nil {
		t.Fatal(err)
	}
	for seq, acc := range map[int64]string{1: "acc-a", 2: "acc-b"} {
		body, err := json.Marshal(protocol.Event{
			Seq: protocol.DecimalU64(seq), Network: "whatsapp", AccountID: acc,
			Kind: "message", Payload: json.RawMessage(`{"text":"x"}`),
		})
		if err != nil {
			t.Fatal(err)
		}
		if _, err := legacy.db.Exec(`INSERT INTO events (seq, body) VALUES (?, ?)`, seq, body); err != nil {
			t.Fatal(err)
		}
	}
	legacySend := uuid.NewString()
	if _, err := legacy.db.Exec(`INSERT INTO sends (request_id, state) VALUES (?, 'in_flight')`, legacySend); err != nil {
		t.Fatal(err)
	}
	if err := legacy.close(); err != nil {
		t.Fatal(err)
	}

	h := openTestHost(t, dir, k)
	pending, err := h.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 2 || pending[0].Body.AccountID != "acc-a" {
		t.Fatalf("migrated pending: %+v %v", pending, err)
	}
	var version int64
	if err := h.(*hostDB).h.db.QueryRow(`SELECT value FROM meta WHERE key = 'schema_version'`).Scan(&version); err != nil || version != hostSchemaVersion {
		t.Fatalf("schema version %d %v, want %d", version, err, hostSchemaVersion)
	}
	var matched int
	if err := h.(*hostDB).h.db.QueryRow(
		`SELECT COUNT(*) FROM events WHERE network = 'whatsapp' AND account_id = 'acc-b'`).Scan(&matched); err != nil || matched != 1 {
		t.Fatalf("backfilled columns: %d %v", matched, err)
	}
	if seq, err := h.AppendEvent(ctx, eventFor("whatsapp", "acc-a")); err != nil || seq != 3 {
		t.Fatalf("sequence after migration: %d %v", seq, err)
	}
	if err := h.PurgeAccount(ctx, "whatsapp", "acc-a"); err != nil {
		t.Fatalf("purge after migration: %v", err)
	}
	pending, _ = h.Pending(ctx, 0, 10)
	if len(pending) != 1 || pending[0].Body.AccountID != "acc-b" {
		t.Fatalf("pending after purge: %+v", pending)
	}
	if err := h.Close(); err != nil {
		t.Fatal(err)
	}
	// A reopen of a migrated store must be a no-op.
	h = openTestHost(t, dir, NewKeyring(testStoreKey(22)))
	pending, err = h.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 1 {
		t.Fatalf("reopen after migration: %+v %v", pending, err)
	}
}

func TestHostDBQuarantinesInvalidLegacyEvents(t *testing.T) {
	ctx := context.Background()
	dir := filepath.Join(t.TempDir(), "store")
	if err := ensureDir(dir); err != nil {
		t.Fatal(err)
	}
	k := newKeyring(t, 41)
	key, err := k.hostKey()
	if err != nil {
		t.Fatal(err)
	}
	legacy, err := openKeyed(ctx, filepath.Join(dir, hostFileName), key)
	clear(key)
	if err != nil {
		t.Fatal(err)
	}
	for _, schema := range []string{hostMetaSchema, hostSchemaV2, hostUpgradeV2, `INSERT INTO meta (key, value) VALUES ('schema_version', 3); UPDATE meta SET value = 4 WHERE key = 'next_seq'`} {
		if _, err := legacy.db.ExecContext(ctx, schema); err != nil {
			t.Fatal(err)
		}
	}
	oversized := strings.Repeat("😀", 100)
	events := []protocol.Event{eventFor("whatsapp", oversized), eventFor("whatsapp", "acc-valid"), eventFor("whatsapp", "acc-valid")}
	events[2].Kind = "legacy_kind"
	var bodies [][]byte
	for i, event := range events {
		event.Seq = protocol.DecimalU64(i + 1)
		body, err := json.Marshal(event)
		if err != nil {
			t.Fatal(err)
		}
		bodies = append(bodies, body)
		if _, err := legacy.db.ExecContext(ctx, `INSERT INTO events (seq, network, account_id, body) VALUES (?, ?, ?, ?)`, i+1, event.Network, event.AccountID, body); err != nil {
			t.Fatal(err)
		}
	}
	if err := legacy.close(); err != nil {
		t.Fatal(err)
	}
	h := openTestHost(t, dir, k)
	var version int
	if err := h.(*hostDB).h.db.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'schema_version'`).Scan(&version); err != nil || version != 4 {
		t.Fatalf("schema version = %d, err = %v", version, err)
	}
	pending, err := h.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 1 || pending[0].Seq != 2 {
		t.Fatalf("pending = %+v, err = %v", pending, err)
	}
	checkQuarantine := func(want int) {
		t.Helper()
		rows := quarantinedEvents(t, h)
		count := 0
		for _, row := range rows {
			seq := int(row.Seq)
			if seq != 1 && seq != 3 {
				t.Fatalf("unexpected sequence %d", seq)
			}
			if row.Network != events[seq-1].Network || row.AccountID != events[seq-1].AccountID || !bytes.Equal(row.Body, bodies[seq-1]) || row.Reason == "" || (want == 1 && seq != 1) {
				t.Fatalf("quarantined row %d not preserved", seq)
			}
			count++
		}
		if count != want {
			t.Fatalf("quarantine count = %d", count)
		}
	}
	checkQuarantine(2)
	if err := h.Close(); err != nil {
		t.Fatal(err)
	}
	h = openTestHost(t, dir, k)
	checkQuarantine(2)
	if err := h.PurgeAccount(ctx, "whatsapp", "acc-valid"); err != nil {
		t.Fatal(err)
	}
	checkQuarantine(1)
}

func TestHostDBMaxSeq(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 22))
	if got, err := h.MaxSeq(ctx); err != nil || got != 0 {
		t.Fatalf("MaxSeq on an empty store: %d %v, want 0", got, err)
	}
	for i := 0; i < 2; i++ {
		if _, err := h.AppendEvent(ctx, testEvent("n")); err != nil {
			t.Fatal(err)
		}
	}
	if got, err := h.MaxSeq(ctx); err != nil || got != 2 {
		t.Fatalf("MaxSeq after two appends: %d %v, want 2", got, err)
	}
	if err := h.AckThrough(ctx, 2); err != nil {
		t.Fatal(err)
	}
	if got, err := h.MaxSeq(ctx); err != nil || got != 2 {
		t.Fatalf("MaxSeq after acking everything: %d %v, want 2 (issued, not pending)", got, err)
	}
}

// The ledger reserves maxSendResultBytes for every row up front, so the byte cap is reached at a
// row count that does not depend on the results written later.
func TestSendLedgerReservesResultBytes(t *testing.T) {
	if testing.Short() {
		t.Skip("writes thousands of durable send rows")
	}
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 23))
	// A long account id makes the byte cap, not the row cap, bind first.
	account := strings.Repeat("a", maxNameBytes)
	perRow := len(uuid.NewString()) + len("whatsapp") + len(account) + maxSendResultBytes
	want := MaxSendBytes / perRow
	if want >= MaxSendRows {
		t.Fatalf("byte cap would not bind before the row cap: %d rows", want)
	}
	var ids []string
	for {
		id := uuid.NewString()
		fresh, err := h.BeginSend(ctx, id, "whatsapp", account)
		if errors.Is(err, ErrLedgerFull) {
			break
		}
		if err != nil || !fresh {
			t.Fatalf("BeginSend %d: fresh=%v err=%v", len(ids), fresh, err)
		}
		ids = append(ids, id)
	}
	if len(ids) != want {
		t.Fatalf("rows before ErrLedgerFull: %d, want %d", len(ids), want)
	}
	// Finishing every row with a largest-size result must not push the ledger past the cap.
	large := strings.Repeat("é", 256)
	for _, id := range ids {
		result := protocol.SendResult{RequestID: protocol.WireUUID(id), Outcome: "sent", RemoteID: &large}
		if err := h.FinishSend(ctx, id, result); err != nil {
			t.Fatalf("FinishSend: %v", err)
		}
	}
	if _, err := h.BeginSend(ctx, uuid.NewString(), "whatsapp", account); !errors.Is(err, ErrLedgerFull) {
		t.Fatalf("BeginSend after finishing with large results: %v, want ErrLedgerFull", err)
	}
}

// A result that encodes past its reservation is refused, and its row stays in flight.
func TestFinishSendRefusesResultPastReservation(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, filepath.Join(t.TempDir(), "store"), newKeyring(t, 24))
	id := uuid.NewString()
	if _, err := h.BeginSend(ctx, id, "whatsapp", "acc-1"); err != nil {
		t.Fatal(err)
	}
	// Each '<' encodes as \u003c, so 256 of them exceed the reservation while still passing Validate.
	remote := strings.Repeat("<", 256)
	result := protocol.SendResult{RequestID: protocol.WireUUID(id), Outcome: "sent", RemoteID: &remote}
	if err := h.FinishSend(ctx, id, result); !errors.Is(err, ErrResultTooLarge) {
		t.Fatalf("FinishSend oversize: %v, want ErrResultTooLarge", err)
	}
	inFlight, err := h.InFlightSends(ctx)
	if err != nil || len(inFlight) != 1 || inFlight[0] != id {
		t.Fatalf("in flight after refusal: %v %v, want [%s]", inFlight, err, id)
	}
}
