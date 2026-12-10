package server

import (
	"context"
	"encoding/json"
	"errors"
	"testing"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

func TestHostDBContract(t *testing.T) {
	t.Run("fakeHost", func(t *testing.T) {
		runHostDBContract(t, func(t *testing.T) store.HostDB {
			h := newFakeHost()
			t.Cleanup(func() {
				if err := h.Close(); err != nil {
					t.Error(err)
				}
			})
			return h
		})
	})
	t.Run("realStoreHost", func(t *testing.T) {
		runHostDBContract(t, func(t *testing.T) store.HostDB {
			key := store.NewKeyring(make([]byte, 32))
			t.Cleanup(func() {
				if err := key.Close(); err != nil {
					t.Error(err)
				}
			})
			h, err := store.OpenHostDB(t.TempDir(), key)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() {
				if err := h.Close(); err != nil {
					t.Error(err)
				}
			})
			return h
		})
	})
}

func runHostDBContract(t *testing.T, newDB func(t *testing.T) store.HostDB) {
	t.Helper()
	db := newDB(t)
	ctx := context.Background()
	max, err := db.MaxSeq(ctx)
	if err != nil || max != 0 {
		t.Fatalf("initial MaxSeq: %d, %v", max, err)
	}
	event := protocol.Event{Network: "whatsapp", AccountID: "a", Kind: "message", Payload: json.RawMessage(`{"text":"hello"}`)}
	for i := uint64(1); i <= 3; i++ {
		if i == 2 {
			event.AccountID = "b"
		}
		if i == 3 {
			event.AccountID = "a"
		}
		seq, err := db.AppendEvent(ctx, event)
		if err != nil || seq != i {
			t.Fatalf("AppendEvent: %d, %v; want %d", seq, err, i)
		}
	}
	pending, err := db.Pending(ctx, 1, 1)
	if err != nil || len(pending) != 1 || pending[0].Seq != 2 || pending[0].Body.Seq != 2 || pending[0].Body.AccountID != "b" {
		t.Fatalf("Pending after 1: %+v, %v", pending, err)
	}
	if err := db.AckThrough(ctx, 4); !errors.Is(err, store.ErrAckAhead) {
		t.Fatalf("ack ahead: %v", err)
	}
	for i := 0; i < 2; i++ {
		if err := db.AckThrough(ctx, 1); err != nil {
			t.Fatal(err)
		}
	}
	pending, err = db.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 2 || pending[0].Seq != 2 || pending[1].Seq != 3 {
		t.Fatalf("Pending after ack: %+v, %v", pending, err)
	}
	max, err = db.MaxSeq(ctx)
	if err != nil || max != 3 {
		t.Fatalf("MaxSeq after ack: %d, %v", max, err)
	}
	idA, idB, missing := uuid.NewString(), uuid.NewString(), uuid.NewString()
	for _, entry := range []struct{ id, account string }{{idA, "a"}, {idB, "b"}} {
		fresh, err := db.BeginSend(ctx, entry.id, "whatsapp", entry.account)
		if err != nil || !fresh {
			t.Fatalf("BeginSend: fresh=%v err=%v", fresh, err)
		}
		fresh, err = db.BeginSend(ctx, entry.id, "whatsapp", entry.account)
		if err != nil || fresh {
			t.Fatalf("duplicate BeginSend: fresh=%v err=%v", fresh, err)
		}
	}
	if err := db.FinishSend(ctx, missing, protocol.SendResult{RequestID: protocol.WireUUID(missing), Outcome: "failed"}); !errors.Is(err, store.ErrUnknownSend) {
		t.Fatalf("unknown send: %v", err)
	}
	if err := db.PurgeAccount(ctx, "whatsapp", "a"); err != nil {
		t.Fatal(err)
	}
	pending, err = db.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 1 || pending[0].Seq != 2 {
		t.Fatalf("pending after purge: %+v, %v", pending, err)
	}
	ids, err := db.InFlightSends(ctx)
	if err != nil || len(ids) != 1 || ids[0] != idB {
		t.Fatalf("in flight after purge: %v, %v", ids, err)
	}
	fresh, err := db.BeginSend(ctx, idA, "whatsapp", "a")
	if err != nil || fresh {
		t.Fatalf("purged send fence: %v, %v", fresh, err)
	}
	result := protocol.SendResult{RequestID: protocol.WireUUID(idB), Outcome: "failed"}
	for i := 0; i < 2; i++ {
		if err := db.FinishSend(ctx, idB, result); err != nil {
			t.Fatal(err)
		}
	}
	ids, err = db.InFlightSends(ctx)
	if err != nil || len(ids) != 0 {
		t.Fatalf("finished sends: %v, %v", ids, err)
	}
	if err := db.AckThrough(ctx, 3); err != nil {
		t.Fatal(err)
	}
	pending, err = db.Pending(ctx, 0, 10)
	if err != nil || len(pending) != 0 {
		t.Fatalf("pending after ack: %+v, %v", pending, err)
	}
}
