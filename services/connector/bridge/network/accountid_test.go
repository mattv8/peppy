package network

import (
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
)

// TestAccountIDDTOsRejectOverByteCap checks every network DTO constructor rejects an account id
// that is under the rune cap but over the store byte cap (the rune-vs-byte mismatch window).
func TestAccountIDDTOsRejectOverByteCap(t *testing.T) {
	over := strings.Repeat("🦄", validate.AccountIDMaxBytes/4+1) // 65 runes, 260 bytes
	at := strings.Repeat("🦄", validate.AccountIDMaxBytes/4)     // 64 runes, 256 bytes

	wantInvalid(t, "account_state", mustErr(NewAccountState("fake", over, AccountConnected, "")))
	wantInvalid(t, "event", mustErr(NewEvent("fake", over, EventMessage, []byte(`{}`))))
	wantInvalid(t, "send_request", mustErr(NewSendRequest(validUUID, "fake", over, "c", "t", "")))
	wantInvalid(t, "media_request", mustErr(NewMediaRequest(validUUID, "fake", over, "m", 1)))
	wantInvalid(t, "complete", mustErr(NewComplete(over, "Alice")))

	// The at-byte-cap id must be accepted by every constructor.
	if _, err := NewAccountState("fake", at, AccountConnected, ""); err != nil {
		t.Fatalf("account_state at byte cap: %v", err)
	}
	if _, err := NewEvent("fake", at, EventMessage, []byte(`{}`)); err != nil {
		t.Fatalf("event at byte cap: %v", err)
	}
	if _, err := NewSendRequest(validUUID, "fake", at, "c", "t", ""); err != nil {
		t.Fatalf("send_request at byte cap: %v", err)
	}
	if _, err := NewMediaRequest(validUUID, "fake", at, "m", 1); err != nil {
		t.Fatalf("media_request at byte cap: %v", err)
	}
	if _, err := NewComplete(at, "Alice"); err != nil {
		t.Fatalf("complete at byte cap: %v", err)
	}
}
