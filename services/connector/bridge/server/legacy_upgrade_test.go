package server

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
	"golang.org/x/crypto/hkdf"
)

func TestLegacyInvalidEventDoesNotBlockDelivery(t *testing.T) {
	ctx := context.Background()
	dir := filepath.Join(t.TempDir(), "store")
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 1)
	}
	k := store.NewKeyring(key)
	defer k.Close()
	host, err := store.OpenHostDB(dir, k)
	if err != nil {
		t.Fatal(err)
	}
	if err := host.Close(); err != nil {
		t.Fatal(err)
	}
	derived := make([]byte, 32)
	if _, err := io.ReadFull(hkdf.New(sha256.New, key, nil, []byte("peppy.connector.host.v1\x00")), derived); err != nil {
		t.Fatal(err)
	}
	db, err := store.OpenDatabase(filepath.Join(dir, "host.db"), derived)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := db.DB.ExecContext(ctx, `DROP TABLE events_quarantine; UPDATE meta SET value = 3 WHERE key = 'schema_version'; UPDATE meta SET value = 3 WHERE key = 'next_seq'`); err != nil {
		t.Fatal(err)
	}
	for i, account := range []string{strings.Repeat("😀", 100), "acc-valid"} {
		event := protocol.Event{Seq: protocol.DecimalU64(i + 1), Network: testNetwork, AccountID: account, Kind: "message", Payload: json.RawMessage(`{}`)}
		body, err := json.Marshal(event)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := db.DB.ExecContext(ctx, `INSERT INTO events (seq, network, account_id, body) VALUES (?, ?, ?, ?)`, i+1, event.Network, account, body); err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	host, err = store.OpenHostDB(dir, k)
	if err != nil {
		t.Fatal(err)
	}
	defer host.Close()
	rig := newRig(t)
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.OpenStores = func(key []byte) (Stores, error) {
		clear(key)
		return Stores{Host: host, Accounts: rig.accounts}, nil
	}
	startServer(t, cfg)
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	frame := conn.next()
	event, ok := frame.Body.(protocol.Event)
	if !ok || event.Seq != 2 || event.AccountID != "acc-valid" {
		t.Fatalf("expected valid event 2, got %#v", frame.Body)
	}
	conn.send(ackFrame(&frame.ID, 2))
	waitFor(t, "legacy event acknowledged", func() bool {
		pending, err := host.Pending(ctx, 0, 10)
		return err == nil && len(pending) == 0
	})
}
