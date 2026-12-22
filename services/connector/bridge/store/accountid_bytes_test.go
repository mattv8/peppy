package store

import (
	"context"
	"strings"
	"testing"

	"github.com/google/uuid"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// atByteCapID is an account id whose byte length is exactly the store's byte cap (256). Each
// rune is four bytes, so 64 runes = 256 bytes: under the rune cap and at the byte cap.
func atByteCapID() string { return strings.Repeat("🦄", validate.AccountIDMaxBytes/4) }

// overByteCapID is 65 four-byte runes: 65 runes (under the 128 rune cap) and 260 bytes (over
// the 256 byte cap). Before the fix this passed ev.Validate() (rune bound only) and was
// durably appended, but every store path (PurgeAccount, BeginSend, OpenAccount, DeleteAccount)
// rejected it — an unrecoverable ledger state.
func overByteCapID() string { return strings.Repeat("🦄", validate.AccountIDMaxBytes/4+1) }

// TestAppendEventRejectsAccountIDOverByteCap is the regression test for the rune-vs-byte
// mismatch: an account id that is short enough in characters to pass the protocol rune bound
// but long enough in bytes to exceed the store cap must be rejected before it is appended, so it
// can never create an un-purgeable ledger row.
func TestAppendEventRejectsAccountIDOverByteCap(t *testing.T) {
	ctx := context.Background()
	h := openTestHost(t, t.TempDir(), newKeyring(t, 30))

	id := overByteCapID()
	if got := validate.AccountID(id); got {
		t.Fatalf("fixture precondition: over-byte-cap id accepted by validate.AccountID")
	}
	ev := testEvent("x")
	ev.AccountID = id
	if _, err := h.AppendEvent(ctx, ev); err == nil {
		t.Fatal("AppendEvent accepted an account id over the store byte cap")
	}

	pending, err := h.Pending(ctx, 0, 10)
	if err != nil {
		t.Fatal(err)
	}
	if len(pending) != 0 {
		t.Fatalf("ledger holds %d events after a rejected append", len(pending))
	}
}

// TestAccountIDAtByteCapRoundTrips confirms that an id at exactly the byte cap (256 bytes, 64
// runes) is accepted by every store path: AppendEvent, PurgeAccount, BeginSend, OpenAccount and
// DeleteAccount. This is the boundary between "always rejected" and "always accepted".
func TestAccountIDAtByteCapRoundTrips(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	k := newKeyring(t, 31)
	h := openTestHost(t, dir, k)
	a := openTestAccounts(t, dir, k)

	id := atByteCapID()
	if got := validate.AccountID(id); !got {
		t.Fatalf("fixture precondition: at-byte-cap id rejected by validate.AccountID")
	}

	// Append + purge round-trip: the row must be purgeable.
	if _, err := h.AppendEvent(ctx, eventFor("fake-net", id)); err != nil {
		t.Fatalf("AppendEvent at byte cap: %v", err)
	}
	if err := h.PurgeAccount(ctx, "fake-net", id); err != nil {
		t.Fatalf("PurgeAccount at byte cap: %v", err)
	}

	// BeginSend at the cap and a subsequent purge of the send row. A v4 UUID avoids the v7
	// replay-horizon check so the row is admitted.
	sendID := uuid.NewString()
	fresh, err := h.BeginSend(ctx, sendID, "fake-net", id)
	if err != nil || !fresh {
		t.Fatalf("BeginSend at byte cap: fresh=%v err=%v", fresh, err)
	}
	if err := h.PurgeAccount(ctx, "fake-net", id); err != nil {
		t.Fatalf("PurgeAccount of begun send at byte cap: %v", err)
	}

	// OpenAccount + DeleteAccount round-trip.
	db, err := a.OpenAccount(ctx, "fake-net", id)
	if err != nil {
		t.Fatalf("OpenAccount at byte cap: %v", err)
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	if err := a.DeleteAccount(ctx, "fake-net", id); err != nil {
		t.Fatalf("DeleteAccount at byte cap: %v", err)
	}
}

// TestAppendEventAccountIDOverByteCapMirrorsStorePaths checks that store paths still reject an
// over-byte-cap id directly (defense-in-depth, independent of the upper-layer validator). Even
// though AppendEvent now never lets such an id into the ledger, the sibling store methods must
// keep refusing it so a future caller cannot create an unrecoverable row.
func TestAppendEventAccountIDOverByteCapMirrorsStorePaths(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	k := newKeyring(t, 32)
	h := openTestHost(t, dir, k)
	a := openTestAccounts(t, dir, k)

	id := overByteCapID()
	ev := protocol.Event{Network: "fake-net", AccountID: id, Kind: "message", Payload: []byte(`{}`)}

	if _, err := h.AppendEvent(ctx, ev); err == nil {
		t.Fatal("AppendEvent: over-byte-cap id accepted")
	}
	if err := h.PurgeAccount(ctx, "fake-net", id); err == nil {
		t.Fatal("PurgeAccount: over-byte-cap id accepted")
	}
	if _, err := h.BeginSend(ctx, uuid.NewString(), "fake-net", id); err == nil {
		t.Fatal("BeginSend: over-byte-cap id accepted")
	}
	if _, err := a.OpenAccount(ctx, "fake-net", id); err == nil {
		t.Fatal("OpenAccount: over-byte-cap id accepted")
	}
	if err := a.DeleteAccount(ctx, "fake-net", id); err == nil {
		t.Fatal("DeleteAccount: over-byte-cap id accepted")
	}
}

// TestMaxNameBytesMatchesAccountIDByteCap guards against the two bounds drifting apart: the
// store's per-identifier byte budget must equal the shared account-id byte cap.
func TestMaxNameBytesMatchesAccountIDByteCap(t *testing.T) {
	if maxNameBytes != validate.AccountIDMaxBytes {
		t.Fatalf("maxNameBytes=%d but validate.AccountIDMaxBytes=%d", maxNameBytes, validate.AccountIDMaxBytes)
	}
}
